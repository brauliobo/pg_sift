//! Live C-ABI cutover for `src/col/f1/scan/prune.c`.
use core::ffi::c_int;
use core::ptr;
use sift_abi::col::{SIFT_COLS_F4, SIFT_COLS_F8, SIFT_COLS_INT, SIFT_COLS_STR};
use sift_pg_base::host_result;

use sift_host::SiftError;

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
    scan_prune_group_tids_impl, scan_prune_places_impl, scan_prune_point_impl,
    scan_prune_range_tids_impl, scan_prune_set_tids_impl, scan_window_empty,
};
use crate::scan::source::seg_test_impl;
use crate::scan::{
    COL_TEST_NON_NULL, COL_TEST_NONE, COL_TEST_NOT_RANGE, COL_TEST_NOT_SET, COL_TEST_RANGE,
    COL_TEST_SET, ColCursorC, PruneRangeC, SIFT_COLO_POINT_ROWS, SIFT_COLO_POINT_TIDS,
    SIFT_COLO_POINTS, SiftColZoneTestC, bit_set, bit_test, cseg_gorder_count_try,
    cseg_gorder_grouped_by, cseg_point_count, cseg_prune_full_try, cseg_prune_sets_try,
    cseg_set_kinds,
};
use crate::seg::SiftColSegmentC;
use crate::store_ops::widescan::{sift_colw_is_wide_pred, sift_rs_colw_prune};
use crate::table::col::api::SiftColDef;
use crate::table::col::dict::SiftColValueC;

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
        // SAFETY: `preds[i]` is valid.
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
    // SAFETY: `c.seg` points to a valid `SiftColSegment`.
    let ncols = unsafe { (*(*(c.seg as *const SiftColSegmentC)).schema).ncols as usize };
    // SAFETY: builds merged per-column range bounds.
    let rc = unsafe { range_cols(ncols, preds, npreds, range, lo, hi) };
    let mut best = u32::MAX;
    for (i, &is_range) in range.iter().enumerate().take(npreds) {
        if is_range && rc.first[i] == i {
            let mut cnt = u32::MAX;
            // SAFETY: queries gorder count via `SIFT_HOST_TRY`.
            let col = unsafe { (*preds.add(i)).col };
            // SAFETY: Caller guarantees valid pointers and ABI preconditions for `cseg_gorder_count_try`.
            unsafe {
                sift_pg_base::host_result!(cseg_gorder_count_try(
                    c.seg, col, false, rc.l[i], rc.h[i], &mut cnt
                ))
            }?;
            best = best.min(cnt);
        }
    }
    Ok(best)
}

#[allow(clippy::too_many_arguments)]
unsafe fn prune_groups(
    src: *mut crate::abi::src::SiftColSourceC,
    seg: *mut sift_pg_col::host::types::SiftColSegmentC,
    c: &mut ColCursorC,
    preds: *const SiftColPredC,
    npreds: usize,
    lo: &[i64],
    hi: &[i64],
    range: &[bool],
    keep: *mut u64,
    gdone: &mut [bool],
) -> Result<(), SiftError> {
    // SAFETY: `seg` points to a valid `SiftColSegment`.
    let ncols = unsafe { (*(*(seg as *const SiftColSegmentC)).schema).ncols as usize };
    // SAFETY: builds merged range bounds.
    let rc = unsafe { range_cols(ncols, preds, npreds, range, lo, hi) };
    for i in 0..npreds {
        if !(range[i] && rc.first[i] == i) {
            continue;
        }
        // SAFETY: `preds[i]` is valid.
        let icol = unsafe { (*preds.add(i)).col };
        for e in 0..npreds {
            if !range[e] || gdone[e] || lo[e] != hi[e] {
                continue;
            }
            // SAFETY: `preds[e]` is valid.
            let ecol = unsafe { (*preds.add(e)).col };
            // SAFETY: Caller guarantees valid pointers and ABI preconditions for `cseg_gorder_grouped_by`.
            if ecol == icol || !unsafe { cseg_gorder_grouped_by(seg, icol, ecol) } {
                continue;
            }
            // SAFETY: prunes grouped range TIDs.
            if unsafe {
                scan_prune_group_tids_impl(
                    src, c, i as c_int, icol, ecol, lo[e], rc.l[i], rc.h[i], keep,
                )?
            } {
                gdone[e] = true;
                for (j, gd) in gdone.iter_mut().enumerate().take(npreds) {
                    // SAFETY: `preds[j]` is valid.
                    if unsafe { (*preds.add(j)).col } == icol {
                        *gd = true;
                    }
                }
                break;
            }
        }
    }
    Ok(())
}

unsafe fn make_test(
    src: *mut crate::abi::src::SiftColSourceC,
    def: *const SiftColDef,
    p: *const SiftColPredC,
    t: *mut SiftCTestC,
) -> Result<(), SiftError> {
    // SAFETY: increments `tests_made` and compiles test via `SIFT_HOST_TRY`.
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
    let sp = src as *const SiftColSourceC;
    // SAFETY: `preds[i]` and `sp` are valid.
    let (p, nsig) = unsafe { (preds.add(i), (*sp).nsig as usize) };
    // SAFETY: `p` is valid and non-null per caller contract.
    if !sig || unsafe { (*p).nvals } < SIG_TEST_NVALS || i >= nsig {
        // SAFETY: compiles uncached numeric test.
        return unsafe { make_test(src, def, p, t) };
    }
    // SAFETY: `sp` points to a valid `SiftColSource`.
    let (sigtest, sigcx) = unsafe { ((*sp).sigtest, (*sp).sigcx) };
    // SAFETY: `i < nsig`.
    let mut slot = unsafe { *sigtest.add(i) };
    if slot.is_null() {
        // SAFETY: switches into `sigcx` and always restores `old`.
        let old = unsafe { sift_r3_mcxt_switch(sigcx) };
        let res = (|| -> Result<*mut SiftCTestC, SiftError> {
            // SAFETY: allocates `SiftCTestC` in `sigcx`.
            let st_ptr = unsafe { pg_alloc(ptr::null_mut(), size_of::<SiftCTestC>(), 8, true)? }
                as *mut SiftCTestC;
            // SAFETY: compiles test into `st_ptr`.
            unsafe { make_test(src, def, p, st_ptr)? };
            Ok(st_ptr)
        })();
        // SAFETY: restores MemoryContext.
        unsafe { sift_r3_mcxt_switch(old) };
        slot = res?;
        // SAFETY: stores cached pointer.
        unsafe { *sigtest.add(i) = slot };
    }
    // SAFETY: copies cached test into `t`.
    unsafe { *t = *slot };
    Ok(())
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
    // SAFETY: `seg` points to a valid `SiftColSegment`.
    let cols = unsafe { (*(*(seg as *const SiftColSegmentC)).schema).cols };
    for i in 0..npreds {
        // SAFETY: checks if range is empty.
        if unsafe { scan_window_empty(keep, pr) } {
            break;
        }
        // SAFETY: `preds[i]` and `cols[col]` are valid.
        let pi = unsafe { &*preds.add(i) };
        // SAFETY: Caller guarantees raw pointer validity and FFI invariants.
        let def = unsafe { cols.add(pi.col as usize) };
        // SAFETY: `def` is valid and non-null per caller contract.
        if unsafe { (*def).store } != SIFT_COLS_INT || unsafe { sift_colw_is_wide_pred(def, pi) } {
            continue;
        }
        // SAFETY: zero-init `SiftCTestC`.
        let mut t: SiftCTestC = unsafe { core::mem::zeroed() };
        // SAFETY: builds numeric test.
        unsafe { num_test(src, def, preds, i, sig, &mut t)? };
        if t.kind != COL_TEST_SET || t.chain {
            continue;
        }
        // SAFETY: copies `t.set[0..t.nset]`.
        let mut vals = unsafe { core::slice::from_raw_parts(t.set, t.nset as usize) }.to_vec();
        for j in 0..npreds {
            if vals.is_empty() {
                break;
            }
            if j == i {
                continue;
            }
            // SAFETY: `preds[j]` is valid.
            let pj = unsafe { &*preds.add(j) };
            // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_colw_is_wide_pred`.
            if pj.col != pi.col || unsafe { sift_colw_is_wide_pred(def, pj) } {
                continue;
            }
            // SAFETY: zero-init `SiftCTestC`.
            let mut u: SiftCTestC = unsafe { core::mem::zeroed() };
            // SAFETY: builds numeric test.
            unsafe { num_test(src, def, preds, j, sig, &mut u)? };
            if !is_key_test(&u) {
                continue;
            }
            // SAFETY: filters `vals` by `sift_ctest_key`.
            vals.retain(|&v| unsafe { crate::core::ctest::sift_ctest_key((&raw const u), v) });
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
            // SAFETY: prunes segment units via `SIFT_HOST_TRY`.
            unsafe {
                sift_pg_base::host_result!(cseg_prune_full_try(
                    seg, pi.col, &t, keep, pr.ulo, pr.uhi, pr.setcut, true
                ))
            }?;
        }
    }
    Ok(())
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
    let mut lo = vec![0i64; npreds.max(1)];
    let mut hi = vec![0i64; npreds.max(1)];
    let mut range = vec![false; npreds.max(1)];
    let mut late = vec![false; npreds.max(1)];
    let mut gdone = vec![false; npreds.max(1)];
    let mut set_ptrs = vec![ptr::null::<i64>(); npreds.max(1)];
    let mut nset = vec![0u32; npreds.max(1)];

    // SAFETY: `seg` and `src` point to valid `SiftColSegment` / `SiftColSource`.
    let (cols, flags) = unsafe {
        (
            (*(*(seg as *const SiftColSegmentC)).schema).cols,
            (*(src as *const SiftColSourceC)).flags,
        )
    };
    if !pr.top.is_null() {
        // SAFETY: `pr.top` is valid.
        unsafe {
            (*pr.top).others = npreds > 1;
            (*pr.top).rhint = u32::MAX;
        }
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
                // SAFETY: `preds[i]` and `cols[col]` are valid.
                let pi = unsafe { &*preds.add(i) };
                // SAFETY: Caller guarantees raw pointer validity and FFI invariants.
                let def = unsafe { cols.add(pi.col as usize) };
                if range[i]
                    // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_colw_is_wide_pred`.
                    || unsafe { sift_colw_is_wide_pred(def, pi) }
                    // SAFETY: Caller guarantees valid pointers and ABI preconditions for `cseg_point_count`.
                    || unsafe { cseg_point_count(seg, pi.col) } == 0
                {
                    continue;
                }
                if first < 0 {
                    first = pi.col;
                }
                keys |= pi.col != first;
                // SAFETY: `def` is valid and non-null per caller contract.
                if unsafe { (*def).store } == SIFT_COLS_STR {
                    continue;
                }
                // SAFETY: zero-init `SiftCTestC`.
                let mut t: SiftCTestC = unsafe { core::mem::zeroed() };
                // SAFETY: builds numeric test.
                unsafe { num_test(src, def, preds, i, sig, &mut t)? };
                range[i] = t.kind == COL_TEST_RANGE;
                lo[i] = t.lo;
                hi[i] = t.hi;
            }
            if keys {
                // SAFETY: computes range hint.
                let rh = unsafe { range_hint(&*pr.top, preds, npreds, &range, &lo, &hi)? };
                // SAFETY: `pr.top` is valid.
                unsafe { (*pr.top).rhint = rh };
            }
        }
        for i in 0..npreds {
            // SAFETY: `preds[i]` and `cols[col]` are valid.
            let pi = unsafe { &*preds.add(i) };
            // SAFETY: Caller guarantees raw pointer validity and FFI invariants.
            let def = unsafe { cols.add(pi.col as usize) };
            // SAFETY: Caller guarantees valid pointers and ABI preconditions for `cseg_point_count`.
            let has_pt = !pr.top.is_null() && unsafe { cseg_point_count(seg, pi.col) } > 0;
            if has_pt != (pass == 1) {
                continue;
            }
            // SAFETY: checks if window is empty.
            if unsafe { scan_window_empty(keep, pr) } {
                break;
            }
            // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_colw_is_wide_pred`.
            if unsafe { sift_colw_is_wide_pred(def, pi) } {
                // SAFETY: invokes `sift_rs_colw_prune`.
                unsafe { sift_rs_colw_prune(seg, pi, keep) }?;
                continue;
            }
            if pass == 1
                // SAFETY: `def` is valid and non-null per caller contract.
                && unsafe { (*def).store } == SIFT_COLS_STR
                && !pr.top.is_null()
                // SAFETY: Caller guarantees valid pointers and ABI preconditions for `scan_prune_places_impl`.
                && unsafe {
                    scan_prune_places_impl(src, &mut *pr.top, i as c_int, pi.col, pi, keep)?
                }
            {
                continue;
            }
            // SAFETY: zero-init `SiftCTestC`.
            let mut t: SiftCTestC = unsafe { core::mem::zeroed() };
            // SAFETY: `def` is valid and non-null per caller contract.
            if unsafe { (*def).store } == SIFT_COLS_STR {
                // SAFETY: builds segment-cached string test.
                unsafe { seg_test_impl(src, seg, def, pi, &mut t)? };
            } else {
                // SAFETY: builds numeric test.
                unsafe { num_test(src, def, preds, i, sig, &mut t)? };
            }
            let pt_done = pass == 1
                && !pr.top.is_null()
                // SAFETY: Caller guarantees valid pointers and ABI preconditions for `scan_prune_point_impl`.
                && unsafe {
                    scan_prune_point_impl(src, seg, &mut *pr.top, i as c_int, pi.col, &t, keep)?
                };
            if !pt_done {
                // SAFETY: Caller guarantees valid pointers and ABI preconditions for `cseg_set_kinds`.
                late[i] = npreds > 1 && unsafe { cseg_set_kinds(seg, pi.col) } != 0;
                // SAFETY: prunes segment units via `SIFT_HOST_TRY`.
                unsafe {
                    host_result!(cseg_prune_full_try(
                        seg, pi.col, &t, keep, pr.ulo, pr.uhi, pr.setcut, !late[i]
                    ))
                }?;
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
        // SAFETY: checks if window is empty.
        if unsafe { scan_window_empty(keep, pr) } {
            break;
        }
        // SAFETY: `preds[i]` and `cols[col]` are valid.
        let pi = unsafe { &*preds.add(i) };
        // SAFETY: Caller guarantees raw pointer validity and FFI invariants.
        let def = unsafe { cols.add(pi.col as usize) };
        // SAFETY: zero-init `SiftCTestC`.
        let mut t: SiftCTestC = unsafe { core::mem::zeroed() };
        // SAFETY: `def` is valid and non-null per caller contract.
        if unsafe { (*def).store } == SIFT_COLS_STR {
            // SAFETY: builds segment-cached string test.
            unsafe { seg_test_impl(src, seg, def, pi, &mut t)? };
        } else {
            // SAFETY: builds numeric test.
            unsafe { num_test(src, def, preds, i, sig, &mut t)? };
        }
        // SAFETY: prunes segment units with set summaries enabled.
        unsafe {
            sift_pg_base::host_result!(cseg_prune_full_try(
                seg, pi.col, &t, keep, pr.ulo, pr.uhi, pr.setcut, true
            ))
        }?;
    }
    if !pr.top.is_null() {
        // SAFETY: prunes grouped range TIDs.
        unsafe {
            prune_groups(
                src,
                seg,
                &mut *pr.top,
                preds,
                npreds,
                &lo,
                &hi,
                &range,
                keep,
                &mut gdone,
            )?;
        }
    }
    for i in 0..npreds {
        if !range[i] {
            continue;
        }
        // SAFETY: checks if window is empty.
        if unsafe { scan_window_empty(keep, pr) } {
            break;
        }
        // SAFETY: `preds[i]` is valid.
        let icol = unsafe { (*preds.add(i)).col };
        // SAFETY: zero-init `SiftCTestC`.
        let mut t: SiftCTestC = unsafe { core::mem::zeroed() };
        t.kind = COL_TEST_RANGE;
        t.lo = lo[i];
        t.hi = hi[i];
        let mut n = 1;
        for j in (i + 1)..npreds {
            // SAFETY: `preds.add` is valid and within bounds per caller contract.
            if range[j] && unsafe { (*preds.add(j)).col } == icol {
                t.lo = t.lo.max(lo[j]);
                t.hi = t.hi.min(hi[j]);
                range[j] = false;
                n += 1;
            }
        }
        if n > 1 && t.lo <= t.hi {
            // SAFETY: prunes set summaries on merged range via `SIFT_HOST_TRY`.
            unsafe {
                sift_pg_base::host_result!(cseg_prune_sets_try(
                    seg, icol, &t, keep, pr.ulo, pr.uhi, pr.setcut
                ))
            }?;
        }
        if !pr.top.is_null() && !gdone[i] {
            // SAFETY: prunes global-order range TIDs.
            let _ = unsafe {
                scan_prune_range_tids_impl(src, &mut *pr.top, i as c_int, icol, t.lo, t.hi, keep)?
            };
        }
    }
    // SAFETY: intersects integer IN-sets against other conjuncts.
    unsafe { prune_set_meets(src, seg, preds, npreds, keep, pr, sig)? };
    if !pr.top.is_null() {
        for i in 0..npreds {
            if set_ptrs[i].is_null() {
                continue;
            }
            // SAFETY: checks if window is empty.
            if unsafe { scan_window_empty(keep, pr) } {
                break;
            }
            // SAFETY: `preds[i]` is valid.
            let icol = unsafe { (*preds.add(i)).col };
            // SAFETY: prunes gorder IN-set TIDs.
            let _ = unsafe {
                scan_prune_set_tids_impl(
                    src,
                    &mut *pr.top,
                    i as c_int,
                    icol,
                    set_ptrs[i],
                    nset[i],
                    keep,
                )?
            };
        }
    }
    Ok(())
}

unsafe fn prune_zone(
    src: *mut crate::abi::src::SiftColSourceC,
    seg: *mut sift_pg_col::host::types::SiftColSegmentC,
    z: &SiftColPruneC,
    keep: *mut u64,
    pr: &PruneRangeC,
) -> Result<(), SiftError> {
    // SAFETY: `seg` points to a valid `SiftColSegment`.
    let nsb = unsafe { (*(seg as *const SiftColSegmentC)).nsb };
    let nw = col_nwords(nsb as usize);
    // SAFETY: prunes predicates on `z`.
    unsafe { prune_preds(src, seg, z.preds, z.npreds.max(0) as usize, keep, pr, false)? };
    if z.any {
        let mut any = vec![0u64; nw];
        let mut kid = vec![0u64; nw];
        for i in 0..(z.nkids.max(0) as usize) {
            // SAFETY: copies `keep` into `kid`.
            unsafe { ptr::copy_nonoverlapping(keep, kid.as_mut_ptr(), nw) };
            // SAFETY: recurses on kid `i`.
            unsafe { prune_zone(src, seg, &*z.kids.add(i), kid.as_mut_ptr(), pr)? };
            for w in 0..nw {
                any[w] |= kid[w];
            }
        }
        // SAFETY: writes union `any` back to `keep`.
        unsafe { ptr::copy_nonoverlapping(any.as_ptr(), keep, nw) };
    } else {
        for i in 0..(z.nkids.max(0) as usize) {
            // SAFETY: recurses on kid `i` in place.
            unsafe { prune_zone(src, seg, &*z.kids.add(i), keep, pr)? };
        }
    }
    Ok(())
}

#[inline]
unsafe fn pred_bytes(src: *const crate::abi::src::SiftColSourceC, col: c_int) -> bool {
    // SAFETY: `src` points to a valid `SiftColSource`.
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
    // SAFETY: `src` points to a valid `SiftColSource`.
    let (nsig, sig, sigsrc) = unsafe {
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
        // SAFETY: `sig[i]` and `p[i]` are valid.
        let (a, b) = unsafe { (&*sig.add(i), &*p.add(i)) };
        if a.col != b.col || a.op != b.op || a.nvals != b.nvals {
            return false;
        }
        // SAFETY: `sigsrc[i]` is valid.
        if b.nvals >= SIG_TEST_NVALS && b.vals == unsafe { *sigsrc.add(i) } {
            continue;
        }
        // SAFETY: checks whether column stores bytes.
        let is_str = unsafe { pred_bytes(src, b.col) };
        let nv = b.nvals.max(0) as usize;
        if !is_str && nv > 0 {
            // SAFETY: compares value arrays bytewise.
            let ab = unsafe {
                core::slice::from_raw_parts(a.vals as *const u8, nv * size_of::<SiftColValueC>())
            };
            // SAFETY: `b.vals as *const u8` is valid and readable for the slice length.
            let bb = unsafe {
                core::slice::from_raw_parts(b.vals as *const u8, nv * size_of::<SiftColValueC>())
            };
            if ab == bb {
                continue;
            }
        }
        for j in 0..nv {
            // SAFETY: `j < nv`.
            let (x, y) = unsafe { (&*a.vals.add(j), &*b.vals.add(j)) };
            if x.len != y.len
                || x.lo != y.lo
                || x.isnull != y.isnull
                || x.overflow != y.overflow
                || x.tag != y.tag
            {
                return false;
            }
            if is_str && y.len > 0 {
                // SAFETY: compares string bytes.
                // SAFETY: `y.v as *const u8` is valid and readable for the slice length.
                let (xs, ys) = unsafe {
                    (
                        core::slice::from_raw_parts(x.v as *const u8, y.len as usize),
                        core::slice::from_raw_parts(y.v as *const u8, y.len as usize),
                    )
                };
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

mod seg;
pub use seg::*;
