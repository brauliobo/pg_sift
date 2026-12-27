use super::*;
use sift_pg_base::host_result;

unsafe fn prune_rows_zone(
    pr: &CSiftF2PullPrune,
    z: &CSiftColPrune,
    lg: &mut CSiftLazyGranule,
    v: *const c_void,
    g: u32,
    rows: *mut u64,
    nrows: u32,
) -> Result<bool, sift_host::SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let index = pr.index;
        let schema = &*sift_f2d_col_rel_schema(index);
        let sc_ncols = schema.ncols;
        let sc_cols = schema.cols;
        let z_preds = z.preds;
        let z_npreds = z.npreds;
        if z_npreds == 1 && !z_preds.is_null() {
            let p0 = &*z_preds;
            if p0.op == (SIFT_COL_CMP_IN as i32) && p0.nvals == 0 {
                ptr::write_bytes(rows, 0, SIFT_CFILT_WORDS);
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
        let mut cp_buf: CSiftCfiltPred = core::mem::zeroed();
        let cp_void = ptr::from_mut(&mut cp_buf).cast::<c_void>();
        for kid in sift_pg_base::guard::opt_slice(z_kids, z_nkids as usize) {
            if kid.nkids > 0
                || kid.npreds == 0
                || !kid.sip.is_null()
                || !kid.set.is_null()
                || kid.range_head > 0
            {
                return Ok(true);
            }
            for p in sift_pg_base::guard::opt_slice(kid.preds, kid.npreds as usize) {
                if p.col < 0
                    || p.col >= sc_ncols
                    || ((p.col + 1) as u32) >= lg_nchunks
                    || pr_has_exc(pr, g, p.col, false)
                    || !sift_f2d_cfilt_compile(
                        cp_void,
                        sc_cols.add(p.col as usize).cast::<c_void>(),
                        p,
                    )
                {
                    return Ok(true);
                }
            }
        }
        let mut chunks = [0i32; 64];
        let mut nc = 0usize;
        for kid in sift_pg_base::guard::opt_slice(z_kids, z_nkids as usize) {
            for k in 0..(kid.npreds as usize) {
                let ch = (*kid.preds.add(k)).col + 1;
                if ch < 0 || (ch as u32) >= lg_nchunks || *lg_loaded.add(ch as usize) {
                    continue;
                }
                if nc >= chunks.len() {
                    host_result!(sift_f2d_lazy_granule_load_try(
                        index,
                        lg_void,
                        chunks.as_ptr(),
                        nc as c_int
                    ))?;
                    nc = 0;
                }
                chunks[nc] = ch;
                nc += 1;
            }
        }
        if nc > 0 {
            sift_pg_base::host_result!(sift_f2d_lazy_granule_load_try(
                index,
                lg_void,
                chunks.as_ptr(),
                nc as c_int
            ))?;
        }
        let nw = (nrows as usize).div_ceil(64);
        let mut zmask = [0u64; SIFT_CFILT_WORDS + 2];
        let mut kmask = [0u64; SIFT_CFILT_WORDS + 2];
        let mut tmp = [0u64; SIFT_CFILT_WORDS + 2];
        for kid in sift_pg_base::guard::opt_slice(z_kids, z_nkids as usize) {
            ptr::copy_nonoverlapping(rows, kmask.as_mut_ptr(), nw);
            for p in sift_pg_base::guard::opt_slice(kid.preds, kid.npreds as usize) {
                if !sift_f2d_cfilt_compile(cp_void, sc_cols.add(p.col as usize).cast::<c_void>(), p)
                {
                    return Ok(true);
                }
                let res: c_int = sift_pg_base::guard::host_out(0, |output, eb| {
                    sift_f2d_granule_filter_live_try(
                        v,
                        cp_void.cast_const(),
                        kmask.as_ptr(),
                        tmp.as_mut_ptr(),
                        output,
                        eb,
                    )
                })?;
                if res == SIFT_CFILT_ALL_FALSE {
                    kmask[..nw].fill(0);
                    break;
                }
                if res == SIFT_CFILT_BITS
                    && sift_f2d_mask_and_gran(
                        kmask.as_mut_ptr(),
                        kmask.as_ptr(),
                        tmp.as_ptr(),
                        nrows as u16,
                    ) == 0
                {
                    break;
                }
            }
            for w in 0..nw {
                zmask[w] |= kmask[w];
            }
        }
        Ok(sift_f2d_mask_and_gran(rows, rows, zmask.as_ptr(), nrows as u16) > 0)
    }
}

#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_rs_f2_pull_prune_rows(
    pr: *const c_void,
    lg: *mut c_void,
    v: *const c_void,
    g: u32,
    rows: *mut u64,
) -> Result<(), sift_host::SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let vhdr = (*v.cast::<CGranuleView>()).hdr;
        let nrows = u32::from((*vhdr).nrows);
        let nw = (nrows as usize).div_ceil(64);
        if slice::from_raw_parts(rows, nw).iter().all(|&w| w == 0) {
            return Ok(());
        }
        let (prr, lgr) = (
            &*pr.cast::<CSiftF2PullPrune>(),
            &mut *lg.cast::<CSiftLazyGranule>(),
        );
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
        let chunk_refs = vhdr.add(1).cast::<CChunkRef>();

        let mut ord: Vec<(usize, u32)> = Vec::with_capacity(npred.max(0) as usize);
        for (k, pk) in sift_pg_base::guard::opt_slice(pred, npred.max(0) as usize)
            .iter()
            .enumerate()
        {
            let ch = pk.col + 1;
            let exc = pr_has_exc(prr, g, pk.col, pk.op == (SIFT_COL_CMP_KEY_EXISTS as i32));
            let mut pred_all = false;
            let mut peb = SiftErrBuf::zeroed();
            let pst = sift_rs_f2_pull_prune_pred_all(pr, g, k as c_int, &mut pred_all, &mut peb);
            if pst != SiftStatus::Ok {
                return Err(err_from_buf(pst, &peb));
            }
            if !*cf_ok.add(k) || exc || (ch as u32) >= lg_nchunks || pred_all {
                continue;
            }
            let len = if *lg_loaded.add(ch as usize) {
                0
            } else {
                ptr::read_unaligned(chunk_refs.add(ch as usize)).len
            };
            ord.push((k, len));
        }
        ord.sort_by_key(|&(_, len)| len);

        let mut mask = [0u64; SIFT_CFILT_WORDS + 2];
        let mut alive = true;
        for (k, _) in ord {
            let ch = (*pred.add(k)).col + 1;
            let is_loaded = *lg_loaded.add(ch as usize);
            if !is_loaded {
                host_result!(sift_f2d_lazy_granule_load_try(index, lg, &ch, 1))?;
            }
            if !*lg_loaded.add(ch as usize) {
                continue;
            }
            let res: c_int = sift_pg_base::guard::host_out(0, |output, eb| {
                sift_f2d_granule_filter_live_try(
                    v,
                    cf.add(k).cast::<c_void>(),
                    rows,
                    mask.as_mut_ptr(),
                    output,
                    eb,
                )
            })?;
            if res == SIFT_CFILT_ALL_FALSE {
                ptr::write_bytes(rows, 0, SIFT_CFILT_WORDS);
                alive = false;
                break;
            }
            if res == SIFT_CFILT_BITS
                && sift_f2d_mask_and_gran(rows, rows, mask.as_ptr(), nrows as u16) == 0
            {
                alive = false;
                break;
            }
        }
        if alive {
            let nzt = prr.nzone_tests;
            let zt = prr.zone_tests;
            for z in 0..(nzt.max(0) as usize) {
                if !prune_rows_zone(prr, &*zt.add(z), lgr, v, g, rows, nrows)? {
                    break;
                }
            }
        }
        Ok(())
    }
}

/// # Safety
/// `lay`, `rows`, `runs`, `nruns` are valid pointers.
pub unsafe fn sift_f2_pull_elem_runs(
    lay: *const c_void,
    rows: *const u64,
    n: u32,
    runs: &mut *mut [u32; 2],
    nruns: &mut c_int,
) -> bool {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let lr = &*lay.cast::<CSiftArrayLayout>();
        let n_elems = lr.n_elems;
        let offsets = lr.offsets;
        let out = pg_alloc(ptr::null_mut(), ((n as usize) / 2 + 1) * 8, false).cast::<[u32; 2]>();
        let mut k = 0usize;
        for r in 0..(n as usize) {
            let bit = ((*rows.add(r >> 6)) >> (r & 63)) & 1;
            let (o0, o1) = (*offsets.add(r), *offsets.add(r + 1));
            if bit == 0 || o0 == o1 {
                continue;
            }
            if k > 0 && (*out.add(k - 1))[1] == o0 {
                (*out.add(k - 1))[1] = o1;
            } else {
                *out.add(k) = [o0, o1];
                k += 1;
            }
        }
        *runs = out;
        *nruns = k as c_int;
        k == 1 && (*out)[0] == 0 && (*out)[1] == n_elems
    }
}

pub unsafe fn sift_rs_f2_pull_prune_pred_all(
    pr: *const c_void,
    g: u32,
    k: c_int,
    all_out: &mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let _f = || {
            let prr = &*pr.cast::<CSiftF2PullPrune>();
            let zk = *prr.zones.add(k as usize);
            if zk.is_null() {
                *all_out = false;
                return Ok(());
            }
            let p = prr.pred.add(k as usize);
            let (pr_ref, cols) = (&*p, (*sift_f2d_col_rel_schema(prr.index)).cols);
            let nrows = u32::from((*prr.dir.add(g as usize)).nrows);
            let pset = (prr
                .psets
                .cast::<u8>()
                .add((k as usize) * SIFT_PRED_SET_SIZE))
            .cast::<c_void>();
            let exc = pr_has_exc(
                prr,
                g,
                pr_ref.col,
                pr_ref.op == (SIFT_COL_CMP_KEY_EXISTS as i32),
            );
            let mut verdict: c_int = 0;

            sift_f2d_zone_verdict_try(
                cols.add(pr_ref.col as usize).cast::<c_void>(),
                p,
                zk.add(g as usize),
                nrows,
                exc,
                pset,
                &mut verdict,
            )?;
            *all_out = verdict == Z_ALL;
            Ok(())
        };
        crate::guard::run_ffi(err, _f)
    }
}

pub unsafe fn sift_rs_f2_pull_prune_all(
    pr: *const c_void,
    g: u32,
    all_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    // SAFETY: `pr` points to a valid `SiftF2PullPrune`.
    let prr = unsafe { &*pr.cast::<CSiftF2PullPrune>() };
    if prr.nzone_tests > 0 {
        *all_out = false;
        return Ok(());
    }
    for k in 0..prr.npred {
        let ok = sift_pg_base::guard::host_out(false, |output, eb| {
            // SAFETY: checks predicate `k`.
            unsafe { sift_rs_f2_pull_prune_pred_all(pr, g, k, output, eb) }
        })?;
        if !ok {
            *all_out = false;
            return Ok(());
        }
    }
    *all_out = true;
    Ok(())
}

pub unsafe fn sift_rs_f2_pull_prune_elems(
    pr: *const c_void,
    v: *const c_void,
    g: u32,
    n_elems: u32,
    verdict_out: &mut c_int,
) -> Result<(), sift_host::SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let prr = &*pr.cast::<CSiftF2PullPrune>();
        if super::open::zones_rule_out(prr, prr.npred, prr.nelem, g, n_elems)? {
            *verdict_out = SIFT_F2_ELEMS_NONE_ZONE;
            return Ok(());
        }
        let elem = prr.elem;
        let edn = prr.elem_dict_none;
        let vhdr = (*v.cast::<CGranuleView>()).hdr;
        let chunk_refs = vhdr.add(1).cast::<CChunkRef>();
        for k in 0..(prr.nelem.max(0) as usize) {
            let leaf = (*elem.add(k)).col;
            let cref = ptr::read_unaligned(chunk_refs.add((leaf + 1) as usize));
            if *edn.add(k)
                && (cref.enc & SIFT_ENC_PART_DICT) != 0
                && (cref.flags & SIFT_CHUNK_HAS_OVERFLOW) == 0
                && !pr_has_exc(prr, g, leaf, true)
            {
                *verdict_out = SIFT_F2_ELEMS_NONE_DICT as i32;
                return Ok(());
            }
        }
        *verdict_out = SIFT_F2_ELEMS_MAYBE as i32;
        Ok(())
    }
}
