use super::*;
use crate::guard::host_try;

pub(crate) unsafe fn scan_keep_cached_impl(
    src: *mut c_void,
    preds: *const SiftColPredC,
    npreds: c_int,
    zones: *const SiftColPruneC,
) -> Result<bool, SiftError> {
    let sp = src as *mut SiftColSourceC;
    // SAFETY: `sp` points to a valid `SiftColSource`.
    let (cols, flags, sig_gen, sigzone, mut sigcx, mcxt) = unsafe {
        (
            (*(*sp).schema).cols,
            (*sp).flags,
            (*sp).sig_gen,
            (*sp).sigzone,
            (*sp).sigcx,
            (*sp).mcxt,
        )
    };
    let n = npreds.max(0) as usize;
    for i in 0..n {
        // SAFETY: `preds[i]` and `cols[col]` are valid.
        let pi = unsafe { &*preds.add(i) };
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_colw_is_wide_pred`.
        if unsafe { sift_colw_is_wide_pred(cols.add(pi.col as usize), pi) } {
            return Ok(false);
        }
        if (flags & SIFT_COLO_POINTS) != 0 && (flags & SIFT_COLO_POINT_ROWS) == 0 {
            return Ok(false);
        }
    }
    // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sig_same`.
    if sig_gen > 0 && sigzone == zones && unsafe { sig_same(src, preds, npreds) } {
        return Ok(true);
    }
    if sigcx.is_null() {
        // SAFETY: creates keep-cache context in `mcxt`.
        host_try(|eb| unsafe {
            r3_a_allocset_create(mcxt, c"sift column keep cache".as_ptr(), &mut sigcx, eb)
        })?;
        // SAFETY: stores `sp->sigcx`.
        unsafe { (*sp).sigcx = sigcx };
    } else {
        // SAFETY: resets `sigcx`.
        unsafe { sift_r3_mcxt_reset(sigcx) };
    }
    // SAFETY: allocates copies of predicates in `sigcx`.
    let sig = unsafe { pg_alloc(sigcx, n.max(1) * size_of::<SiftColPredC>(), 8, true)? }
        as *mut SiftColPredC;
    // SAFETY: Caller guarantees valid pointers and ABI preconditions for `pg_alloc`.
    let sigsrc = unsafe { pg_alloc(sigcx, n.max(1) * size_of::<*const SiftColValueC>(), 8, true)? }
        as *mut *const SiftColValueC;
    for i in 0..n {
        // SAFETY: `preds[i]` is valid.
        let pi = unsafe { &*preds.add(i) };
        let nv = pi.nvals.max(0) as usize;
        // SAFETY: allocates value array in `sigcx`.
        let v = unsafe { pg_alloc(sigcx, nv.max(1) * size_of::<SiftColValueC>(), 8, true)? }
            as *mut SiftColValueC;
        if nv > 0 {
            // SAFETY: copies `pi.vals`.
            unsafe { ptr::copy_nonoverlapping(pi.vals, v, nv) };
        }
        // SAFETY: checks whether column stores bytes.
        let is_str = unsafe { pred_bytes(src, pi.col) };
        if is_str {
            for j in 0..nv {
                // SAFETY: `v[j]` is valid.
                let vj = unsafe { &mut *v.add(j) };
                if vj.len > 0 {
                    // SAFETY: copies string bytes into `sigcx`.
                    let s = unsafe { pg_alloc(sigcx, vj.len as usize, 1, false)? } as *mut u8;
                    // SAFETY: Source and destination buffers are valid, non-overlapping, and sized for the copy.
                    unsafe { ptr::copy_nonoverlapping(vj.v as *const u8, s, vj.len as usize) };
                    vj.v = s as usize;
                }
            }
        }
        // SAFETY: writes copied predicate and original vals pointer.
        unsafe {
            *sig.add(i) = SiftColPredC {
                col: pi.col,
                op: pi.op,
                nvals: pi.nvals,
                vals: v,
                collid: 0,
                exc_pass: false,
            };
            *sigsrc.add(i) = pi.vals;
        }
    }
    // SAFETY: allocates `sigtest` and updates `src` cache metadata.
    let sigtest = unsafe { pg_alloc(sigcx, n.max(1) * size_of::<*mut SiftCTestC>(), 8, true)? }
        as *mut *mut SiftCTestC;
    // SAFETY: `sp` points to a valid `SiftColSource`.
    unsafe {
        (*sp).sig = sig;
        (*sp).sigsrc = sigsrc;
        (*sp).nsig = npreds;
        (*sp).sigtest = sigtest;
        (*sp).sigzone = zones;
        (*sp).sig_gen = sig_gen + 1;
    }
    Ok(true)
}

/// C-ABI FFI entrypoint for `scan_keep_cached`.
///
/// # Safety
/// Caller must pass valid pointers.
pub unsafe fn sift_rs_scan_keep_cached(
    src: *mut c_void,
    preds: *const SiftColPredC,
    npreds: c_int,
    zones: *const SiftColPruneC,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: caller provides valid pointers.
        let r = unsafe { scan_keep_cached_impl(src, preds, npreds, zones)? };
        // SAFETY: `out` is valid.
        unsafe { *out = r };
        Ok(())
    })
}

unsafe fn prune_points_once(
    src: *mut c_void,
    seg: *mut c_void,
    c: &mut ColCursorC,
    preds: *const SiftColPredC,
    npreds: usize,
) -> Result<(), SiftError> {
    // SAFETY: `src` points to a valid `SiftColSource`.
    let sigcx = unsafe { (*(src as *const SiftColSourceC)).sigcx };
    // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_r3_mcxt_switch`.
    let old = unsafe { sift_r3_mcxt_switch(sigcx) };
    let res = (|| -> Result<(), SiftError> {
        // SAFETY: `seg` points to a valid `SiftColSegment`.
        let cols = unsafe { (*(*(seg as *const SiftColSegmentC)).schema).cols };
        for i in 0..npreds {
            // SAFETY: `preds[i]` and `cols[col]` are valid.
            let pi = unsafe { &*preds.add(i) };
            // SAFETY: Caller guarantees raw pointer validity and FFI invariants.
            let def = unsafe { cols.add(pi.col as usize) };
            // SAFETY: Caller guarantees valid pointers and ABI preconditions for `r3_c_cseg_point_count`.
            if unsafe { r3_c_cseg_point_count(seg, pi.col) } == 0
                // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_colw_is_wide_pred`.
                || unsafe { sift_colw_is_wide_pred(def, pi) }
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
                unsafe { num_test(src, def, preds, i, true, &mut t)? };
            }
            // SAFETY: prunes by point directory.
            if unsafe { scan_prune_point_impl(src, seg, c, i as c_int, pi.col, &t, c.ckeep)? }
                // SAFETY: `def` is valid and non-null per caller contract.
                && unsafe { (*def).parent } < 0
            {
                break;
            }
        }
        if c.prow.is_null() && !c.ptids {
            let mut lo = vec![0i64; npreds.max(1)];
            let mut hi = vec![0i64; npreds.max(1)];
            let mut range = vec![false; npreds.max(1)];
            let mut gdone = vec![false; npreds.max(1)];
            for i in 0..npreds {
                // SAFETY: `preds[i]` and `cols[col]` are valid.
                let pi = unsafe { &*preds.add(i) };
                // SAFETY: Caller guarantees raw pointer validity and FFI invariants.
                let def = unsafe { cols.add(pi.col as usize) };
                // SAFETY: `def` is valid and non-null per caller contract.
                if unsafe { (*def).store } == SIFT_COLS_STR
                    // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_colw_is_wide_pred`.
                    || unsafe { sift_colw_is_wide_pred(def, pi) }
                {
                    continue;
                }
                // SAFETY: zero-init `SiftCTestC`.
                let mut t: SiftCTestC = unsafe { core::mem::zeroed() };
                // SAFETY: builds numeric test.
                unsafe { num_test(src, def, preds, i, true, &mut t)? };
                range[i] = t.kind == SIFT_CT_RANGE;
                lo[i] = t.lo;
                hi[i] = t.hi;
            }
            // SAFETY: prunes grouped range TIDs.
            unsafe {
                prune_groups(
                    src, seg, c, preds, npreds, &lo, &hi, &range, c.ckeep, &mut gdone,
                )?;
            }
        }
        Ok(())
    })();
    // SAFETY: restores caller MemoryContext.
    unsafe { sift_r3_mcxt_switch(old) };
    res
}

#[allow(clippy::too_many_arguments)]
unsafe fn prune_new_words(
    src: *mut c_void,
    c: &mut ColCursorC,
    preds: *const SiftColPredC,
    npreds: usize,
    zones: *const SiftColPruneC,
    nzones: usize,
    w0: u32,
    w1: u32,
) -> Result<(), SiftError> {
    let seg = c.seg;
    // SAFETY: `seg` points to a valid `SiftColSegment`.
    let nsb = unsafe { (*(seg as *const SiftColSegmentC)).nsb };
    let mut w = w0;
    while w < w1 {
        // SAFETY: checks `c.cdone`.
        if unsafe { bit_test(c.cdone, w) } {
            w += 1;
            continue;
        }
        let mut e = w;
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `bit_test`.
        while e < w1 && !unsafe { bit_test(c.cdone, e) } {
            // SAFETY: marks word `e` done.
            unsafe { bit_set(c.cdone, e) };
            e += 1;
        }
        let br = PruneRangeC {
            ulo: w * 64,
            uhi: (e * 64).min(nsb),
            setcut: c.csetcut,
            top: ptr::null_mut(),
        };
        // SAFETY: prunes newly covered unit range.
        unsafe { prune_preds(src, seg, preds, npreds, c.ckeep, &br, true)? };
        for i in 0..nzones {
            // SAFETY: `zones[i]` is valid.
            unsafe { prune_zone(src, seg, &*zones.add(i), c.ckeep, &br)? };
        }
        w = e;
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn scan_prune_segment_impl(
    src: *mut c_void,
    c: &mut ColCursorC,
    preds: *const SiftColPredC,
    npreds: c_int,
    zones: *const SiftColPruneC,
    nzones: c_int,
    sb_lo: u32,
    sb_hi: u32,
    cached: bool,
) -> Result<(), SiftError> {
    let seg = c.seg;
    let sp = src as *mut SiftColSourceC;
    // SAFETY: `seg` and `sp` point to valid `SiftColSegment` / `SiftColSource`.
    let (nsb, seg_gen, flags, sig_gen, sigcx) = unsafe {
        let sg = &*(seg as *const SiftColSegmentC);
        (
            sg.nsb,
            sg.entry.seg_gen,
            (*sp).flags,
            (*sp).sig_gen,
            (*sp).sigcx,
        )
    };
    let nw = col_nwords(nsb as usize);
    // SAFETY: computes unit range lower bounds.
    let ulo = unsafe { r3_c_cseg_unit_lower_bound(seg, sb_lo) };
    let uhi = if sb_hi == u32::MAX {
        nsb
    } else {
        // SAFETY: computes unit lower bound for `sb_hi`.
        unsafe { r3_c_cseg_unit_lower_bound(seg, sb_hi) }
    };
    // SAFETY: resets cursor heap valid flag (`COL_HEAD_RESET`).
    unsafe { (*sp).hvalid = false };
    c.cur = ulo;
    c.end = uhi;
    c.ps = ptr::null_mut();

    let cache_miss = !cached || c.cgen != sig_gen || c.cseg != seg || c.cseg_gen != seg_gen;
    if cache_miss {
        c.prow = ptr::null_mut();
        c.ptids = false;
        c.ptidv = ptr::null_mut();
        c.nptidv = 0;
    }
    let np = npreds.max(0) as usize;
    let nz = nzones.max(0) as usize;
    if cached {
        if cache_miss {
            // SAFETY: allocates cached keep/setcut/done bitmaps in `sigcx`.
            unsafe {
                c.ckeep = pg_alloc(sigcx, nw * size_of::<u64>(), 8, false)?.cast();
                ptr::write_bytes(c.ckeep, 0xFF, nw);
                if (nsb % 64) != 0 {
                    *c.ckeep.add((nsb / 64) as usize) = (1u64 << (nsb % 64)) - 1;
                }
                c.csetcut = pg_alloc(sigcx, nw * size_of::<u64>(), 8, true)?.cast();
                c.cdone = pg_alloc(sigcx, nw * size_of::<u64>(), 8, true)?.cast();
                c.cgen = sig_gen;
                c.cseg = seg;
                c.cseg_gen = seg_gen;
            }
            if (flags & SIFT_COLO_POINT_ROWS) != 0 {
                let mut listed = false;
                for i in 0..np {
                    // SAFETY: `preds[i]` is valid.
                    let col = unsafe { (*preds.add(i)).col };
                    // SAFETY: Caller guarantees valid pointers and ABI preconditions for `r3_c_cseg_point_count`.
                    listed |= unsafe { r3_c_cseg_point_count(seg, col) } > 0;
                }
                if listed {
                    // SAFETY: prunes all unit words first.
                    unsafe { prune_new_words(src, c, preds, np, zones, nz, 0, nsb.div_ceil(64))? };
                }
                // SAFETY: evaluates point directories once for segment.
                unsafe { prune_points_once(src, seg, c, preds, np)? };
            }
        }
        // SAFETY: prunes any untested words in `[ulo, uhi)`.
        unsafe { prune_new_words(src, c, preds, np, zones, nz, ulo / 64, uhi.div_ceil(64))? };
        c.keep = c.ckeep;
        c.setcut = c.csetcut;
        return Ok(());
    }
    // SAFETY: allocates uncached per-begin bitmaps in CurrentMemoryContext.
    let setcut = unsafe { pg_alloc(ptr::null_mut(), nw * size_of::<u64>(), 8, true)? } as *mut u64;
    // SAFETY: Caller guarantees valid pointers and ABI preconditions for `pg_alloc`, `null_mut`.
    let keep = unsafe { pg_alloc(ptr::null_mut(), nw * size_of::<u64>(), 8, true)? } as *mut u64;
    // SAFETY: initializes all bits up to `nsb`.
    unsafe {
        ptr::write_bytes(keep, 0xFF, nw);
        if (nsb % 64) != 0 {
            *keep.add((nsb / 64) as usize) = (1u64 << (nsb % 64)) - 1;
        }
    }
    c.keep = keep;
    let pr = PruneRangeC {
        ulo,
        uhi,
        setcut,
        top: if (flags & SIFT_COLO_POINTS) != 0 {
            c as *mut ColCursorC
        } else {
            ptr::null_mut()
        },
    };
    let zr = PruneRangeC {
        ulo,
        uhi,
        setcut,
        top: ptr::null_mut(),
    };
    // SAFETY: prunes predicates and zone trees.
    unsafe { prune_preds(src, seg, preds, np, keep, &pr, false)? };
    for i in 0..nz {
        // SAFETY: `zones[i]` is valid.
        unsafe { prune_zone(src, seg, &*zones.add(i), keep, &zr)? };
    }
    c.setcut = setcut;
    Ok(())
}

/// C-ABI FFI entrypoint for `scan_prune_segment`.
///
/// # Safety
/// Caller must pass valid pointers.
#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_rs_scan_prune_segment(
    src: *mut c_void,
    c: *mut ColCursorC,
    preds: *const SiftColPredC,
    npreds: c_int,
    zones: *const SiftColPruneC,
    nzones: c_int,
    sb_lo: u32,
    sb_hi: u32,
    cached: bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: caller provides valid pointers.
        unsafe {
            scan_prune_segment_impl(
                src, &mut *c, preds, npreds, zones, nzones, sb_lo, sb_hi, cached,
            )
        }
    })
}

/// C-ABI FFI entrypoint for `sift_col_zone_rows`.
///
/// # Safety
/// Caller must pass valid pointers.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_col_zone_rows(
    src: *mut c_void,
    tests: *const SiftColZoneTestC,
    ntests: c_int,
    col: c_int,
    desc: bool,
    want: u64,
    out: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `src` points to a valid `SiftColSource`.
        let (cols, nseg, seg_arr, nmem, mem_arr) = unsafe {
            let sp = &*(src as *const SiftColSourceC);
            (
                (*sp.schema).cols,
                sp.nseg as usize,
                sp.seg as *const ColCursorC,
                sp.nmem as usize,
                sp.mem,
            )
        };
        // SAFETY: `cols.add` is valid and within bounds per caller contract.
        let ranked = unsafe { (*cols.add(col as usize)).store } == SIFT_COLS_INT;
        let nt = ntests.max(0) as usize;
        let mut zu = Vec::<(i64, i64, u32)>::new();
        let mut rows: u64 = 0;
        for i in 0..nseg {
            // SAFETY: `seg_arr[i]` is valid.
            let seg = unsafe { (*seg_arr.add(i)).seg };
            // SAFETY: `seg` points to a valid `SiftColSegment`.
            let (nsb, sbdir) = unsafe {
                let sg = &*(seg as *const SiftColSegmentC);
                (sg.nsb, sg.sbdir)
            };
            for u in 0..nsb {
                let mut kept = true;
                for ti in 0..nt {
                    // SAFETY: `tests[ti]` is valid.
                    let tt = unsafe { &*tests.add(ti) };
                    // SAFETY: `cols.add` is valid and within bounds per caller contract.
                    if unsafe { (*cols.add(tt.col as usize)).store } != SIFT_COLS_INT {
                        continue;
                    }
                    // SAFETY: zero-init `SiftCZoneC`.
                    let mut z: SiftCZoneC = unsafe { core::mem::zeroed() };
                    // SAFETY: queries zone via `SIFT_HOST_TRY`.
                    host_try(|eb| unsafe { r3_a_cseg_zone_try(seg, tt.col, u, &mut z, eb) })?;
                    let mut hit = tt.nvals == 0;
                    for vi in 0..(tt.nvals.max(0) as usize) {
                        if tt.vals[vi] >= z.min && tt.vals[vi] <= z.max {
                            hit = true;
                            break;
                        }
                    }
                    if !(hit && z.min <= tt.hi && z.max >= tt.lo) {
                        kept = false;
                        break;
                    }
                }
                if !kept {
                    continue;
                }
                // SAFETY: zero-init `SiftCZoneC`.
                let mut z: SiftCZoneC = unsafe { core::mem::zeroed() };
                // SAFETY: queries sort-column zone via `SIFT_HOST_TRY`.
                host_try(|eb| unsafe { r3_a_cseg_zone_try(seg, col, u, &mut z, eb) })?;
                // SAFETY: `u < nsb`.
                let urows = unsafe { (*sbdir.add(u as usize)).nrows };
                if z.nvals == 0 || !ranked {
                    rows += u64::from(urows);
                } else {
                    let lo_v = if desc { !z.max } else { z.min };
                    let hi_v = if desc { !z.min } else { z.max };
                    zu.push((lo_v, hi_v, urows));
                }
            }
        }
        zu.sort_by_key(|&(_, hi_v, _)| hi_v);
        let mut before: u64 = 0;
        let mut cut = i64::MAX;
        for &(_, hi_v, urows) in &zu {
            if before >= want {
                break;
            }
            before += u64::from(urows);
            cut = hi_v;
        }
        for &(lo_v, _, urows) in &zu {
            if before < want || lo_v <= cut {
                rows += u64::from(urows);
            }
        }
        for i in 0..nmem {
            // SAFETY: `mem_arr[i].b` is valid.
            rows += u64::from(unsafe { (*(*mem_arr.add(i)).b).nrows });
        }
        // SAFETY: `out` is valid.
        unsafe { *out = rows };
        Ok(())
    })
}
