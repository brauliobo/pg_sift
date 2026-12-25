use super::*;

unsafe fn prune_rows_zone(
    pr: &CSiftF2PullPrune,
    z: &CSiftColPrune,
    lg: &mut CSiftLazyGranule,
    v: *const c_void,
    g: u32,
    rows: *mut u64,
    nrows: u32,
) -> Result<bool, sift_host::SiftError> {
    let index = pr.index;
    // SAFETY: reads schema.
    let schema = unsafe { &*sift_f2d_col_rel_schema(index).cast::<CSiftColSchema>() };
    let sc_ncols = schema.ncols;
    let sc_cols = schema.cols;
    let z_preds = z.preds;
    let z_npreds = z.npreds;
    if z_npreds == 1 && !z_preds.is_null() {
        // SAFETY: `z_preds[0]` is readable.
        let p0 = unsafe { &*z_preds };
        if p0.op == (SIFT_COLOP_IN as i32) && p0.nvals == 0 {
            // SAFETY: zeroes `rows`.
            unsafe { ptr::write_bytes(rows, 0, SIFT_CFILT_WORDS) };
            return Ok(false);
        }
    }
    if !z.any
        || z.nkids == 0
        || z_npreds > 0
        || !z.sip.is_null()
        || !z.set.is_null()
        || z.range_head > 0
    {
        return Ok(true);
    }
    let z_nkids = z.nkids;
    let z_kids = z.kids;
    let lg_nchunks = lg.nchunks;
    let lg_loaded = lg.loaded;
    let lg_void = ptr::from_mut(lg).cast::<c_void>();
    // SAFETY: `CSiftCfiltPred` is a plain-old-data C struct valid when zeroed.
    let mut cp_buf: CSiftCfiltPred = unsafe { core::mem::zeroed() };
    let cp_void = ptr::from_mut(&mut cp_buf).cast::<c_void>();
    for j in 0..(z_nkids as usize) {
        // SAFETY: `j < z_nkids`.
        let kid = unsafe { &*z_kids.add(j) };
        if kid.nkids > 0
            || kid.npreds == 0
            || !kid.sip.is_null()
            || !kid.set.is_null()
            || kid.range_head > 0
        {
            return Ok(true);
        }
        for k in 0..(kid.npreds as usize) {
            // SAFETY: `k < kid.npreds`.
            let p = unsafe { &*kid.preds.add(k) };
            if p.col < 0
                || p.col >= sc_ncols
                || ((p.col + 1) as u32) >= lg_nchunks
                || pr_has_exc(pr, g, p.col, false)
                // SAFETY: compiles compressed filter predicate.
                || !unsafe {
                    sift_f2d_cfilt_compile(
                        cp_void,
                        sc_cols.add(p.col as usize).cast::<c_void>(),
                        p,
                    )
                }
            {
                return Ok(true);
            }
        }
    }
    let mut chunks = [0i32; 64];
    let mut nc = 0usize;
    for j in 0..(z_nkids as usize) {
        // SAFETY: `j < z_nkids`.
        let kid = unsafe { &*z_kids.add(j) };
        for k in 0..(kid.npreds as usize) {
            // SAFETY: `k < kid.npreds`.
            let ch = unsafe { (*kid.preds.add(k)).col } + 1;
            // SAFETY: `ch < lg_nchunks` checked before indexing `lg_loaded`.
            if ch < 0 || (ch as u32) >= lg_nchunks || unsafe { *lg_loaded.add(ch as usize) } {
                continue;
            }
            if nc >= chunks.len() {
                crate::guard::host_try(|eb| {
                    // SAFETY: loads chunk batch under SIFT_HOST_TRY.
                    unsafe {
                        sift_f2d_lazy_granule_load_try(
                            index,
                            lg_void,
                            chunks.as_ptr(),
                            nc as c_int,
                            eb,
                        )
                    }
                })?;
                nc = 0;
            }
            chunks[nc] = ch;
            nc += 1;
        }
    }
    if nc > 0 {
        crate::guard::host_try(|eb| {
            // SAFETY: loads remaining chunks under SIFT_HOST_TRY.
            unsafe {
                sift_f2d_lazy_granule_load_try(index, lg_void, chunks.as_ptr(), nc as c_int, eb)
            }
        })?;
    }
    let nw = (nrows as usize).div_ceil(64);
    let mut zmask = [0u64; SIFT_CFILT_WORDS + 2];
    let mut kmask = [0u64; SIFT_CFILT_WORDS + 2];
    let mut tmp = [0u64; SIFT_CFILT_WORDS + 2];
    for j in 0..(z_nkids as usize) {
        // SAFETY: `j < z_nkids`.
        let kid = unsafe { &*z_kids.add(j) };
        // SAFETY: copies `nw` words of `rows`.
        unsafe { ptr::copy_nonoverlapping(rows, kmask.as_mut_ptr(), nw) };
        for k in 0..(kid.npreds as usize) {
            // SAFETY: `k < kid.npreds`.
            let p = unsafe { &*kid.preds.add(k) };
            // SAFETY: compiles compressed filter predicate.
            if !unsafe {
                sift_f2d_cfilt_compile(cp_void, sc_cols.add(p.col as usize).cast::<c_void>(), p)
            } {
                return Ok(true);
            }
            let mut res: c_int = 0;
            crate::guard::host_try(|eb| {
                // SAFETY: runs compressed filter under SIFT_HOST_TRY.
                unsafe {
                    sift_f2d_granule_filter_live_try(
                        v,
                        cp_void.cast_const(),
                        kmask.as_ptr(),
                        tmp.as_mut_ptr(),
                        &mut res,
                        eb,
                    )
                }
            })?;
            if res == SIFT_CFILT_ALL_FALSE {
                kmask[..nw].fill(0);
                break;
            }
            if res == SIFT_CFILT_BITS
                // SAFETY: intersects `kmask` with `tmp`.
                && unsafe {
                    sift_f2d_mask_and_gran(
                        kmask.as_mut_ptr(),
                        kmask.as_ptr(),
                        tmp.as_ptr(),
                        nrows as u16,
                    )
                } == 0
            {
                break;
            }
        }
        for w in 0..nw {
            zmask[w] |= kmask[w];
        }
    }
    // SAFETY: intersects `rows` with `zmask`.
    Ok(unsafe { sift_f2d_mask_and_gran(rows, rows, zmask.as_ptr(), nrows as u16) } > 0)
}

/// # Safety
/// Direct C-ABI entrypoint for `sift_f2_pull_prune_rows`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_pull_prune_rows(
    pr: *const c_void,
    lg: *mut c_void,
    v: *const c_void,
    g: u32,
    rows: *mut u64,
) {
    let idx = unsafe { (*pr.cast::<CSiftF2PullPrune>()).index };
    unsafe {
        crate::r3_f2_pc_ffi::pg_rs_call(idx, |eb| {
            sift_rs_f2_pull_prune_rows(pr, lg, v, g, rows, eb)
        });
    }
}

#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_f2_pull_prune_rows(
    pr: *const c_void,
    lg: *mut c_void,
    v: *const c_void,
    g: u32,
    rows: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `v` points to a valid `SiftGranuleView` whose `hdr` is non-null.
        let vhdr = unsafe { (*v.cast::<CGranuleView>()).hdr };
        // SAFETY: `vhdr` points to a valid `SiftGranuleHeader`.
        let nrows = u32::from(unsafe { (*vhdr).nrows });
        let nw = (nrows as usize).div_ceil(64);
        // SAFETY: checks whether any row bit is set.
        if unsafe { slice::from_raw_parts(rows, nw) }
            .iter()
            .all(|&w| w == 0)
        {
            return Ok(());
        }
        // SAFETY: `pr` and `lg` point to valid C structs.
        let (prr, lgr) = unsafe {
            (
                &*pr.cast::<CSiftF2PullPrune>(),
                &mut *lg.cast::<CSiftLazyGranule>(),
            )
        };
        let cf = if !prr.part_cf.is_null() {
            prr.part_cf.cast_const()
        } else {
            prr.cf.cast_const()
        };
        let npred = prr.npred;
        let pred = prr.pred;
        let cf_ok = prr.cf_ok;
        let index = prr.index;
        let lg_nchunks = lgr.nchunks;
        let lg_loaded = lgr.loaded;
        // SAFETY: flexible `SiftChunkRef chunks[]` starts immediately after `SiftGranuleHeader`.
        let chunk_refs = unsafe { vhdr.add(1) }.cast::<CChunkRef>();

        let mut ord: Vec<(usize, u32)> = Vec::with_capacity(npred.max(0) as usize);
        for k in 0..(npred.max(0) as usize) {
            // SAFETY: `k < npred`.
            let pk = unsafe { &*pred.add(k) };
            let ch = pk.col + 1;
            let exc = pr_has_exc(prr, g, pk.col, pk.op == (SIFT_COLOP_KEY_EXISTS as i32));
            let mut pred_all = false;
            let mut peb = SiftErrBuf::zeroed();
            // SAFETY: checks whether predicate k is already satisfied on all rows.
            let pst = unsafe {
                sift_rs_f2_pull_prune_pred_all(pr, g, k as c_int, &mut pred_all, &mut peb)
            };
            if pst != SiftStatus::Ok {
                return Err(err_from_buf(pst, &peb));
            }
            // SAFETY: `k < npred` and `ch < lg_nchunks` checked.
            if !unsafe { *cf_ok.add(k) } || exc || (ch as u32) >= lg_nchunks || pred_all {
                continue;
            }
            // SAFETY: `ch < lg_nchunks`.
            let len = if unsafe { *lg_loaded.add(ch as usize) } {
                0
            } else {
                // SAFETY: `ch < lg_nchunks`, `chunk_refs` is 8-byte aligned after 16-byte header.
                unsafe { ptr::read_unaligned(chunk_refs.add(ch as usize)).len }
            };
            ord.push((k, len));
        }
        ord.sort_by_key(|&(_, len)| len);

        let mut mask = [0u64; SIFT_CFILT_WORDS + 2];
        let mut alive = true;
        for (k, _) in ord {
            // SAFETY: `k < npred`.
            let ch = unsafe { (*pred.add(k)).col } + 1;
            // SAFETY: `ch < lg_nchunks`.
            let is_loaded = unsafe { *lg_loaded.add(ch as usize) };
            if !is_loaded {
                crate::guard::host_try(|eb| {
                    // SAFETY: loads chunk under SIFT_HOST_TRY.
                    unsafe { sift_f2d_lazy_granule_load_try(index, lg, &ch, 1, eb) }
                })?;
            }
            // SAFETY: `ch < lg_nchunks`.
            if !unsafe { *lg_loaded.add(ch as usize) } {
                continue;
            }
            let mut res: c_int = 0;
            crate::guard::host_try(|eb| {
                // SAFETY: filters compressed chunk under SIFT_HOST_TRY.
                unsafe {
                    sift_f2d_granule_filter_live_try(
                        v,
                        cf.add(k).cast::<c_void>(),
                        rows,
                        mask.as_mut_ptr(),
                        &mut res,
                        eb,
                    )
                }
            })?;
            if res == SIFT_CFILT_ALL_FALSE {
                // SAFETY: zeroes `rows`.
                unsafe { ptr::write_bytes(rows, 0, SIFT_CFILT_WORDS) };
                alive = false;
                break;
            }
            if res == SIFT_CFILT_BITS
                // SAFETY: intersects `rows` with `mask`.
                && unsafe { sift_f2d_mask_and_gran(rows, rows, mask.as_ptr(), nrows as u16) } == 0
            {
                alive = false;
                break;
            }
        }
        if alive {
            let nzt = prr.nzone_tests;
            let zt = prr.zone_tests;
            for z in 0..(nzt.max(0) as usize) {
                // SAFETY: `z < nzt`.
                if !unsafe { prune_rows_zone(prr, &*zt.add(z), lgr, v, g, rows, nrows)? } {
                    break;
                }
            }
        }
        Ok(())
    })
}

/// # Safety
/// `lay`, `rows`, `runs`, `nruns` are valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_pull_elem_runs(
    lay: *const c_void,
    rows: *const u64,
    n: u32,
    runs: *mut *mut [u32; 2],
    nruns: *mut c_int,
) -> bool {
    // SAFETY: `lay` points to a valid `SiftArrayLayout`.
    let lr = unsafe { &*lay.cast::<CSiftArrayLayout>() };
    let n_elems = lr.n_elems;
    let offsets = lr.offsets;
    // SAFETY: allocates runs array in CurrentMemoryContext.
    let out =
        unsafe { pg_alloc(ptr::null_mut(), ((n as usize) / 2 + 1) * 8, false) }.cast::<[u32; 2]>();
    let mut k = 0usize;
    for r in 0..(n as usize) {
        // SAFETY: `rows` has at least `n.div_ceil(64)` words; `offsets` has `n + 1` u32s.
        let bit = (unsafe { *rows.add(r >> 6) } >> (r & 63)) & 1;
        // SAFETY: `r + 1 <= n`.
        let o0 = unsafe { *offsets.add(r) };
        // SAFETY: `r + 1 <= n`.
        let o1 = unsafe { *offsets.add(r + 1) };
        if bit == 0 || o0 == o1 {
            continue;
        }
        // SAFETY: `k - 1 < allocated`.
        if k > 0 && unsafe { (*out.add(k - 1))[1] } == o0 {
            // SAFETY: extends previous contiguous run.
            unsafe { (*out.add(k - 1))[1] = o1 };
        } else {
            // SAFETY: starts new run.
            unsafe { *out.add(k) = [o0, o1] };
            k += 1;
        }
    }
    // SAFETY: writes outputs.
    unsafe {
        *runs = out;
        *nruns = k as c_int;
    }
    // SAFETY: `k == 1` implies `out[0]` was written above.
    k == 1 && unsafe { (*out)[0] == 0 && (*out)[1] == n_elems }
}

/// # Safety
/// Direct C-ABI entrypoint for `sift_f2_pull_prune_pred_all`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_pull_prune_pred_all(pr: *const c_void, g: u32, k: c_int) -> bool {
    let idx = unsafe { (*pr.cast::<CSiftF2PullPrune>()).index };
    unsafe {
        crate::r3_f2_pc_ffi::pg_rs_call_out(idx, false, |b, eb| {
            sift_rs_f2_pull_prune_pred_all(pr, g, k, b, eb)
        })
    }
}

pub unsafe extern "C" fn sift_rs_f2_pull_prune_pred_all(
    pr: *const c_void,
    g: u32,
    k: c_int,
    all_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `pr` points to a valid `SiftF2PullPrune`.
        let prr = unsafe { &*pr.cast::<CSiftF2PullPrune>() };
        // SAFETY: `k < prr.npred`.
        let zk = unsafe { *prr.zones.add(k as usize) };
        if zk.is_null() {
            // SAFETY: `all_out` is writable.
            unsafe { *all_out = false };
            return Ok(());
        }
        // SAFETY: `k < prr.npred`.
        let p = unsafe { prr.pred.add(k as usize) };
        // SAFETY: `p` is readable.
        let pr_ref = unsafe { &*p };
        // SAFETY: reads schema cols.
        let cols = unsafe { (*sift_f2d_col_rel_schema(prr.index).cast::<CSiftColSchema>()).cols };
        // SAFETY: `g < ngranules`.
        let nrows = u32::from(unsafe { (*prr.dir.add(g as usize)).nrows });
        // SAFETY: `psets[k]`.
        let pset = unsafe {
            prr.psets
                .cast::<u8>()
                .add((k as usize) * SIFT_PRED_SET_SIZE)
        }
        .cast::<c_void>();
        let exc = pr_has_exc(
            prr,
            g,
            pr_ref.col,
            pr_ref.op == (SIFT_COLOP_KEY_EXISTS as i32),
        );
        let mut verdict: c_int = 0;
        crate::guard::host_try(|eb| {
            // SAFETY: evaluates zone verdict under SIFT_HOST_TRY.
            unsafe {
                sift_f2d_zone_verdict_try(
                    cols.add(pr_ref.col as usize).cast::<c_void>(),
                    p,
                    zk.add(g as usize),
                    nrows,
                    exc,
                    pset,
                    &mut verdict,
                    eb,
                )
            }
        })?;
        // SAFETY: `all_out` is writable.
        unsafe { *all_out = verdict == Z_ALL };
        Ok(())
    })
}

/// # Safety
/// Direct C-ABI entrypoint for `sift_f2_pull_prune_all`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_pull_prune_all(pr: *const c_void, g: u32) -> bool {
    let idx = unsafe { (*pr.cast::<CSiftF2PullPrune>()).index };
    unsafe {
        crate::r3_f2_pc_ffi::pg_rs_call_out(idx, false, |b, eb| {
            sift_rs_f2_pull_prune_all(pr, g, b, eb)
        })
    }
}

pub unsafe extern "C" fn sift_rs_f2_pull_prune_all(
    pr: *const c_void,
    g: u32,
    all_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `pr` points to a valid `SiftF2PullPrune`.
        let prr = unsafe { &*pr.cast::<CSiftF2PullPrune>() };
        if prr.nzone_tests > 0 {
            // SAFETY: `all_out` is writable.
            unsafe { *all_out = false };
            return Ok(());
        }
        for k in 0..prr.npred {
            let mut ok = false;
            crate::guard::host_try(|eb| {
                // SAFETY: checks predicate `k`.
                unsafe { sift_rs_f2_pull_prune_pred_all(pr, g, k, &mut ok, eb) }
            })?;
            if !ok {
                // SAFETY: `all_out` is writable.
                unsafe { *all_out = false };
                return Ok(());
            }
        }
        // SAFETY: `all_out` is writable.
        unsafe { *all_out = true };
        Ok(())
    })
}

/// # Safety
/// Direct C-ABI entrypoint for `sift_f2_pull_prune_elems`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_pull_prune_elems(
    pr: *const c_void,
    v: *const c_void,
    g: u32,
    n_elems: u32,
) -> c_int {
    let idx = unsafe { (*pr.cast::<CSiftF2PullPrune>()).index };
    unsafe {
        crate::r3_f2_pc_ffi::pg_rs_call_out(idx, 0, |vr, eb| {
            sift_rs_f2_pull_prune_elems(pr, v, g, n_elems, vr, eb)
        })
    }
}

pub unsafe extern "C" fn sift_rs_f2_pull_prune_elems(
    pr: *const c_void,
    v: *const c_void,
    g: u32,
    n_elems: u32,
    verdict_out: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `pr` points to a valid `SiftF2PullPrune`.
        let prr = unsafe { &*pr.cast::<CSiftF2PullPrune>() };
        // SAFETY: checks element zones.
        if unsafe { super::open::zones_rule_out(prr, prr.npred, prr.nelem, g, n_elems)? } {
            // SAFETY: `verdict_out` is writable.
            unsafe { *verdict_out = SIFT_F2_ELEMS_NONE_ZONE };
            return Ok(());
        }
        let elem = prr.elem;
        let edn = prr.elem_dict_none;
        // SAFETY: `v` points to a valid `SiftGranuleView` whose `hdr` is non-null.
        let vhdr = unsafe { (*v.cast::<CGranuleView>()).hdr };
        // SAFETY: flexible `SiftChunkRef chunks[]` follows `SiftGranuleHeader`.
        let chunk_refs = unsafe { vhdr.add(1) }.cast::<CChunkRef>();
        for k in 0..(prr.nelem.max(0) as usize) {
            // SAFETY: `k < prr.nelem`.
            let leaf = unsafe { (*elem.add(k)).col };
            // SAFETY: `leaf + 1` indexes `chunk_refs`.
            let cref = unsafe { ptr::read_unaligned(chunk_refs.add((leaf + 1) as usize)) };
            // SAFETY: `k < prr.nelem`.
            if unsafe { *edn.add(k) }
                && (cref.enc & SIFT_ENC_PART_DICT) != 0
                && (cref.flags & SIFT_CHUNK_HAS_OVERFLOW) == 0
                && !pr_has_exc(prr, g, leaf, true)
            {
                // SAFETY: `verdict_out` is writable.
                unsafe { *verdict_out = SIFT_F2_ELEMS_NONE_DICT };
                return Ok(());
            }
        }
        // SAFETY: `verdict_out` is writable.
        unsafe { *verdict_out = SIFT_F2_ELEMS_MAYBE };
        let _ = pg_free;
        Ok(())
    })
}
