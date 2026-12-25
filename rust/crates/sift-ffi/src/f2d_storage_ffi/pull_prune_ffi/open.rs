use super::*;

/// # Safety
/// Called via `SIFT_RS_CALL` trampoline for `sift_f2_pull_prune_open`.
#[allow(clippy::too_many_arguments)]
/// # Safety
/// Caller upholds C-ABI invariants for `sift_f2_pull_prune_open`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_pull_prune_open(
    p_0: *mut c_void,
    p_1: *mut c_void,
    p_2: *mut c_void,
    p_3: *const c_void,
    p_4: *mut c_void,
) {
    // SAFETY: `pg_rs_call` drops Rust locals before any PG error raise.
    unsafe {
        crate::r3_f2_pc_ffi::pg_rs_call(p_1, |eb| {
            sift_rs_f2_pull_prune_open(p_0, p_1, p_2, p_3, p_4, eb)
        })
    };
}

pub unsafe extern "C" fn sift_rs_f2_pull_prune_open(
    pr: *mut c_void,
    index: *mut c_void,
    pin: *mut c_void,
    cd: *const c_void,
    st_ptr: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `pin`, `pr`, and `st_ptr` point to valid C structs.
        let (pinr, prr, stats) = unsafe {
            (
                &*pin.cast::<CSiftF2PartPin>(),
                &mut *pr.cast::<CSiftF2PullPrune>(),
                &mut *st_ptr.cast::<CSiftF2PullStats>(),
            )
        };
        let part = pinr.part.cast_const();
        let part_void = part.cast::<c_void>();
        let gdir = pinr.gdir.cast_const();
        // SAFETY: `part` points to a valid `SiftPart`.
        let phdr = unsafe { &(*part).hdr };
        let part_ncols = u32::from(phdr.ncols);
        let ng = phdr.ngranules;
        let pgen = phdr.part_gen;

        let npred = prr.npred;
        let pred = prr.pred;
        let nelem = prr.nelem;
        let elem = prr.elem;
        let nzt = prr.nzone_tests;
        let zt = prr.zone_tests;
        let nleaf = npred + nelem;

        prr.part = part;
        prr.zs = if nzt > 0 {
            // SAFETY: checks whether `SEC_ZONES` exists on `part`.
            unsafe { sift_f2d_part_section(part_void, SEC_ZONES) }
        } else {
            ptr::null()
        };
        prr.dir = gdir;
        prr.span = 0;
        prr.next = 0;
        prr.end = ng;
        prr.part_cf = ptr::null_mut();
        prr.skip = ptr::null_mut();
        prr.sq = ptr::null_mut();
        prr.daymask = ptr::null();
        prr.dm_use = false;

        if npred > 0 {
            let mut dm: *const c_void = ptr::null();
            let mut eb = SiftErrBuf::zeroed();
            // SAFETY: reads pinned daymask under SIFT_HOST_TRY.
            let st = unsafe { sift_f2d_pin_daymask_try(index, pin, &mut dm, &mut eb) };
            if st != SiftStatus::Ok {
                return Err(err_from_buf(st, &eb));
            }
            let dm_p = dm.cast::<CSiftDaymask>();
            prr.daymask = dm_p;
            if !dm_p.is_null() {
                // SAFETY: `dm_p` points to a valid `SiftDaymask`.
                let dm_col = c_int::from(unsafe { (*dm_p).col });
                let mut dm_use = false;
                let mut dm_lo = 0i64;
                let mut dm_hi = 0i64;
                // SAFETY: computes leaf time window for daymask column.
                if !unsafe {
                    sift_f2_time_window_leaf(
                        dm_col,
                        pred,
                        npred,
                        &mut dm_use,
                        &mut dm_lo,
                        &mut dm_hi,
                    )
                } {
                    dm_use = false;
                }
                prr.dm_use = dm_use;
                prr.dm_lo = dm_lo;
                prr.dm_hi = dm_hi;
            }
        }

        // SAFETY: allocates `zones` and optional `zone_by_leaf`.
        let zones = unsafe {
            pg_alloc(
                ptr::null_mut(),
                (nleaf.max(1) as usize) * core::mem::size_of::<*mut CZone>(),
                true,
            )
        }
        .cast::<*mut CZone>();
        let zbl = if nzt > 0 {
            // SAFETY: allocates `zone_by_leaf`.
            unsafe {
                pg_alloc(
                    ptr::null_mut(),
                    (part_ncols as usize) * core::mem::size_of::<*mut CZone>(),
                    true,
                )
            }
            .cast::<*mut CZone>()
        } else {
            ptr::null_mut()
        };
        prr.zones = zones;
        prr.zone_by_leaf = zbl;

        let mut nexc: c_int = 0;
        let mut exc: *const CVariantExcSummary = ptr::null();
        if nleaf + nzt > 0 {
            let mut eb = SiftErrBuf::zeroed();
            // SAFETY: reads pinned exception summary under SIFT_HOST_TRY.
            let st = unsafe { sift_f2d_pin_exc_try(index, pin, &mut nexc, &mut exc, &mut eb) };
            if st != SiftStatus::Ok {
                return Err(err_from_buf(st, &eb));
            }
        }
        // SAFETY: reads schema.
        let schema_void = unsafe { sift_f2d_col_rel_schema(index) };
        // SAFETY: `schema_void` points to a valid `SiftColSchema`.
        let sch = unsafe { &*schema_void.cast::<CSiftColSchema>() };
        let sc_ncols = sch.ncols;
        let mut pruned_leaf = vec![false; sc_ncols.max(1) as usize];
        for k in 0..nleaf {
            // SAFETY: reads predicate column index.
            let col = if k < npred {
                // SAFETY: `k < npred`.
                unsafe { (*pred.add(k as usize)).col }
            } else {
                // SAFETY: `k - npred < nelem`.
                unsafe { (*elem.add((k - npred) as usize)).col }
            };
            if col >= 0 && (col as usize) < pruned_leaf.len() {
                pruned_leaf[col as usize] = true;
            }
        }
        if nzt > 0 {
            // SAFETY: marks zone-test leaves.
            unsafe { sift_f2d_prune_leaves(zt.cast::<c_void>(), nzt, pruned_leaf.as_mut_ptr()) };
        }
        let mut npatch: c_int = 0;
        let mut patch: *const CVariantExcSummary = ptr::null();
        let mut peb = SiftErrBuf::zeroed();
        // SAFETY: extracts column-delta patch exceptions.
        let pst = unsafe {
            sift_f2d_cdi_exceptions_try(
                cd,
                ptr::null(),
                0,
                pruned_leaf.as_ptr(),
                sc_ncols,
                &mut npatch,
                &mut patch,
                &mut peb,
            )
        };
        if pst != SiftStatus::Ok {
            return Err(err_from_buf(pst, &peb));
        }
        let mut eeb = SiftErrBuf::zeroed();
        // SAFETY: merges column-delta exceptions into `exc`.
        let est = unsafe {
            sift_f2d_cdi_exceptions_try(
                cd,
                exc,
                nexc,
                pruned_leaf.as_ptr(),
                sc_ncols,
                &mut nexc,
                &mut exc,
                &mut eeb,
            )
        };
        if est != SiftStatus::Ok {
            return Err(err_from_buf(est, &eeb));
        }
        prr.exc = exc;
        prr.nexc = nexc;
        prr.patch = patch;
        prr.npatch = npatch;

        for k in 0..nleaf {
            // SAFETY: reads predicate column index.
            let leaf = if k < npred {
                // SAFETY: `k < npred`.
                unsafe { (*pred.add(k as usize)).col }
            } else {
                // SAFETY: `k - npred < nelem`.
                unsafe { (*elem.add((k - npred) as usize)).col }
            };
            let mut zp: *mut CZone = ptr::null_mut();
            let mut zeb = SiftErrBuf::zeroed();
            // SAFETY: reads pinned zones for `leaf`.
            let zst = unsafe { sift_f2d_pin_zones_try(index, pin, leaf, &mut zp, &mut zeb) };
            if zst != SiftStatus::Ok {
                return Err(err_from_buf(zst, &zeb));
            }
            // SAFETY: `k < nleaf`.
            unsafe { *zones.add(k as usize) = zp };
            if !zbl.is_null()
                && leaf >= 0
                && (leaf as u32) < part_ncols
                // SAFETY: `leaf < part_ncols`.
                && unsafe { (*zbl.add(leaf as usize)).is_null() }
            {
                // SAFETY: `leaf < part_ncols`.
                unsafe { *zbl.add(leaf as usize) = zp };
            }
        }
        if !zbl.is_null() {
            let mut leaves = vec![false; part_ncols.max(1) as usize];
            // SAFETY: marks zone-test leaves.
            unsafe { sift_f2d_prune_leaves(zt.cast::<c_void>(), nzt, leaves.as_mut_ptr()) };
            for (leaf, &want) in leaves.iter().enumerate().take(part_ncols as usize) {
                // SAFETY: `leaf < part_ncols`.
                if want && unsafe { (*zbl.add(leaf)).is_null() } {
                    let mut zp: *mut CZone = ptr::null_mut();
                    let mut zeb = SiftErrBuf::zeroed();
                    // SAFETY: reads pinned zones for `leaf`.
                    let zst = unsafe {
                        sift_f2d_pin_zones_try(index, pin, leaf as c_int, &mut zp, &mut zeb)
                    };
                    if zst != SiftStatus::Ok {
                        return Err(err_from_buf(zst, &zeb));
                    }
                    // SAFETY: `leaf < part_ncols`.
                    unsafe { *zbl.add(leaf) = zp };
                }
            }
        }

        // SAFETY: allocates `elem_dict_none`.
        let edn = unsafe { pg_alloc(ptr::null_mut(), nelem.max(1) as usize, true) }.cast::<bool>();
        prr.elem_dict_none = edn;
        for k in 0..(nelem as usize) {
            let mut none = false;
            let mut eb = SiftErrBuf::zeroed();
            // SAFETY: checks element string dictionary predicate.
            let st = unsafe {
                sift_f2d_elem_dict_none_try(index, part_void, elem.add(k), &mut none, &mut eb)
            };
            if st != SiftStatus::Ok {
                return Err(err_from_buf(st, &eb));
            }
            // SAFETY: `k < nelem`.
            unsafe { *edn.add(k) = none };
        }

        let mut nspans: c_int = 0;
        if npred == 0 {
            nspans = c_int::from(ng > 0);
            prr.spans.items = prr.spans.local.as_mut_ptr();
            prr.spans.local[0] = [0, ng];
        } else {
            // SAFETY: reads `SiftF2Rel`.
            let f = unsafe { sift_f2d_f2_rel(index) };
            let keys_ptr = ptr::from_ref(&prr.keys);
            let plan_ptr = ptr::from_ref(&prr.plan).cast::<c_void>();
            let spans_ptr = ptr::from_mut(&mut prr.spans);
            let mut seb = SiftErrBuf::zeroed();
            // SAFETY: computes granule spans.
            let sst = unsafe {
                sift_rs_f2_granule_spans(
                    index,
                    part_void,
                    f.cast(),
                    keys_ptr,
                    plan_ptr,
                    spans_ptr,
                    ptr::null_mut(),
                    &mut nspans,
                    &mut seb,
                )
            };
            if sst != SiftStatus::Ok {
                return Err(err_from_buf(sst, &seb));
            }
        }
        prr.nspans = nspans;
        let items = prr.spans.items;
        let mut kept = 0u32;
        for i in 0..(nspans.max(0) as usize) {
            // SAFETY: `i < nspans`.
            let sp = unsafe { *items.add(i) };
            kept += sp[1] - sp[0];
        }
        stats.granules_key_skipped += i64::from(ng - kept);

        let router = prr.router;
        if !router.is_null() {
            // SAFETY: filters spans through scope router.
            nspans = unsafe { sift_f2d_router_filter_spans(router, pgen, items, nspans) };
            prr.nspans = nspans;
            let mut after = 0u32;
            for i in 0..(nspans.max(0) as usize) {
                // SAFETY: `i < nspans`.
                let sp = unsafe { *items.add(i) };
                after += sp[1] - sp[0];
            }
            stats.granules_router_skipped += i64::from(kept - after);
            kept = after;
        }

        if npred > 0 && kept > 0 {
            let cf = prr.cf.cast_const();
            let cf_ok = prr.cf_ok.cast_const();
            let cf_bytes = (npred as usize) * core::mem::size_of::<CSiftCfiltPred>();
            // SAFETY: allocates `part_cf`.
            let pcf =
                unsafe { pg_alloc(ptr::null_mut(), cf_bytes, false) }.cast::<CSiftCfiltPred>();
            // SAFETY: copies `cf` into `part_cf`.
            unsafe { ptr::copy_nonoverlapping(cf, pcf, npred as usize) };
            prr.part_cf = pcf;
            let mut cfilt_ok = false;
            let mut eb = SiftErrBuf::zeroed();
            // SAFETY: binds part dictionaries/FSST to `part_cf`.
            let st = unsafe {
                sift_f2d_part_cfilt_try(
                    index,
                    part_void,
                    schema_void.cast(),
                    exc,
                    nexc,
                    pred,
                    npred,
                    cf_ok,
                    pcf.cast::<c_void>(),
                    &mut cfilt_ok,
                    &mut eb,
                )
            };
            if st != SiftStatus::Ok {
                return Err(err_from_buf(st, &eb));
            }
            if !cfilt_ok {
                stats.granules_dict_skipped += i64::from(kept);
                prr.nspans = 0;
                return Ok(());
            }
            let mut skip: *mut c_void = ptr::null_mut();
            let mut skeb = SiftErrBuf::zeroed();
            // SAFETY: opens skip reader under SIFT_HOST_TRY.
            let skst = unsafe { sift_f2d_skip_open_try(index, part_void, &mut skip, &mut skeb) };
            if skst != SiftStatus::Ok {
                return Err(err_from_buf(skst, &skeb));
            }
            prr.skip = skip;
            if !skip.is_null() {
                // SAFETY: allocates `sq` pointer array.
                let sq = unsafe {
                    pg_alloc(
                        ptr::null_mut(),
                        (npred as usize) * core::mem::size_of::<*mut c_void>(),
                        true,
                    )
                }
                .cast::<*mut c_void>();
                prr.sq = sq;
                let cols = sch.cols;
                let psets = prr.psets.cast::<u8>();
                for k in 0..(npred as usize) {
                    // SAFETY: `k < npred`.
                    let pk = unsafe { pred.add(k) };
                    // SAFETY: `(*pk).col` indexes `cols`.
                    let cdef = unsafe { cols.add((*pk).col as usize) }.cast::<c_void>();
                    // SAFETY: `k < npred`.
                    let pdict = unsafe { (*pcf.add(k)).part };
                    // SAFETY: `psets[k]` stride is `SIFT_PRED_SET_SIZE` (88).
                    let pset = unsafe { psets.add(k * SIFT_PRED_SET_SIZE) }.cast::<c_void>();
                    let mut sqk: *mut c_void = ptr::null_mut();
                    let mut qeb = SiftErrBuf::zeroed();
                    // SAFETY: builds skip query under SIFT_HOST_TRY.
                    let qst = unsafe {
                        sift_f2d_skip_query_try(skip, cdef, pk, pdict, pset, &mut sqk, &mut qeb)
                    };
                    if qst != SiftStatus::Ok {
                        return Err(err_from_buf(qst, &qeb));
                    }
                    // SAFETY: `k < npred`.
                    unsafe { *sq.add(k) = sqk };
                }
            }
        }
        Ok(())
    })
}

/// # Safety
/// `pr` is writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_pull_prune_range(pr: *mut c_void, lo: u32, hi: u32) {
    // SAFETY: `pr` points to a valid `SiftF2PullPrune`.
    let prr = unsafe { &mut *pr.cast::<CSiftF2PullPrune>() };
    let nspans = prr.nspans.max(0) as usize;
    let items = prr.spans.items;
    let sp = if nspans == 0 || items.is_null() {
        &[]
    } else {
        // SAFETY: `items` holds `nspans` pairs.
        unsafe { slice::from_raw_parts(items, nspans) }
    };
    prr.span = sp.partition_point(|s| s[1] <= lo) as c_int;
    prr.next = lo;
    prr.end = hi;
}

pub(super) unsafe fn zones_rule_out(
    pr: &CSiftF2PullPrune,
    from: c_int,
    n: c_int,
    g: u32,
    nrows: u32,
) -> Result<bool, sift_host::SiftError> {
    // SAFETY: reads schema cols.
    let cols = unsafe { (*sift_f2d_col_rel_schema(pr.index).cast::<CSiftColSchema>()).cols };
    let npred = pr.npred;
    let pred = pr.pred;
    let elem = pr.elem;
    let zones = pr.zones;
    let psets = pr.psets.cast::<u8>();
    for k in from..(from + n) {
        // SAFETY: `k` in `0..npred+nelem`.
        let p = if k < npred {
            // SAFETY: `k < npred`.
            unsafe { pred.add(k as usize) }
        } else {
            // SAFETY: `k - npred < nelem`.
            unsafe { elem.add((k - npred) as usize) }
        };
        // SAFETY: `k` in `0..npred+nelem`.
        let zk = unsafe { *zones.add(k as usize) };
        if zk.is_null() {
            continue;
        }
        // SAFETY: `p` is readable.
        let pr_ref = unsafe { &*p };
        let exc = pr_has_exc(
            pr,
            g,
            pr_ref.col,
            pr_ref.op == (SIFT_COLOP_KEY_EXISTS as i32),
        );
        // SAFETY: `col_def` for `pr_ref.col`.
        let cdef = unsafe { cols.add(pr_ref.col as usize) }.cast::<c_void>();
        // SAFETY: `psets[k]`.
        let pset = unsafe { psets.add((k as usize) * SIFT_PRED_SET_SIZE) }.cast::<c_void>();
        let mut verdict: c_int = 0;
        let mut eb = SiftErrBuf::zeroed();
        // SAFETY: evaluates zone verdict under SIFT_HOST_TRY.
        let st = unsafe {
            sift_f2d_zone_verdict_try(
                cdef,
                p,
                zk.add(g as usize),
                nrows,
                exc,
                pset,
                &mut verdict,
                &mut eb,
            )
        };
        if st != SiftStatus::Ok {
            return Err(err_from_buf(st, &eb));
        }
        if verdict == Z_NONE {
            return Ok(true);
        }
    }
    Ok(false)
}

/// # Safety
/// Direct C-ABI entrypoint for `sift_f2_pull_prune_next`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_pull_prune_next(
    pr: *mut c_void,
    g_out: *mut u32,
    st_ptr: *mut c_void,
) -> bool {
    let idx = unsafe { (*pr.cast::<CSiftF2PullPrune>()).index };
    unsafe {
        crate::r3_f2_pc_ffi::pg_rs_call_out(idx, false, |b, eb| {
            sift_rs_f2_pull_prune_next(pr, g_out, st_ptr, b, eb)
        })
    }
}

pub unsafe extern "C" fn sift_rs_f2_pull_prune_next(
    pr: *mut c_void,
    g_out: *mut u32,
    st_ptr: *mut c_void,
    has_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `has_out`, `pr`, and `st_ptr` are valid.
        let (prr, stats) = unsafe {
            *has_out = false;
            (
                &mut *pr.cast::<CSiftF2PullPrune>(),
                &mut *st_ptr.cast::<CSiftF2PullStats>(),
            )
        };
        let nspans = prr.nspans;
        let items = prr.spans.items;
        let end = prr.end;
        let router = prr.router;
        let part = prr.part;
        let part_void = part.cast::<c_void>();
        // SAFETY: `part` points to a valid `SiftPart`.
        let pgen = unsafe { (*part).hdr.part_gen };
        let dir = prr.dir;
        let npred = prr.npred;
        let pred = prr.pred;
        let zones = prr.zones;
        let skip = prr.skip;
        let sq = prr.sq;
        let index = prr.index;
        let dm = prr.daymask;
        let dm_use = prr.dm_use;
        let dm_lo = prr.dm_lo;
        let dm_hi = prr.dm_hi;
        let nzt = prr.nzone_tests;
        let zt = prr.zone_tests;
        let zs = prr.zs;
        let zbl = prr.zone_by_leaf.cast::<*const CZone>();
        let exc = prr.exc;
        let nexc = prr.nexc;

        loop {
            let span = prr.span;
            if span >= nspans {
                break;
            }
            // SAFETY: `span < nspans`.
            let sp = unsafe { *items.add(span as usize) };
            let next = prr.next.max(sp[0]);
            prr.next = next;
            if next >= sp[1] {
                prr.span = span + 1;
                continue;
            }
            if next >= end {
                break;
            }
            let at = next;
            prr.next = at + 1;
            // SAFETY: C-ABI pointers and verified offsets.
            if !router.is_null() && !unsafe { sift_f2d_router_wants(router, pgen, at) } {
                stats.granules_router_skipped += 1;
                continue;
            }
            // SAFETY: `dir[at].nrows`.
            let nrows = u32::from(unsafe { (*dir.add(at as usize)).nrows });
            // SAFETY: evaluates zone verdicts.
            let mut zskip = unsafe { zones_rule_out(prr, 0, npred, at, nrows)? };
            if !zskip && dm_use && !dm.is_null() {
                // SAFETY: `dm` points to a valid `SiftDaymask`.
                let dm_col = c_int::from(unsafe { (*dm).col });
                if !pr_has_exc(prr, at, dm_col, true)
                    && !pr_has_exc(prr, at, dm_col, false)
                    // SAFETY: checks daymask overlap for granule `at`.
                    && !unsafe { sift_f2d_daymask_overlaps(dm.cast::<c_void>(), at, dm_lo, dm_hi) }
                {
                    zskip = true;
                }
            }
            if !zskip && nzt > 0 {
                // SAFETY: reads schema.
                let schema = unsafe { sift_f2d_col_rel_schema(index) };
                let mut eb = SiftErrBuf::zeroed();
                // SAFETY: evaluates compound zone tests under SIFT_HOST_TRY.
                let st = unsafe {
                    sift_f2d_prune_exclude_part_try(
                        index,
                        zt.cast::<c_void>(),
                        nzt,
                        schema,
                        part_void,
                        zs,
                        zbl,
                        at,
                        nrows,
                        exc,
                        nexc,
                        &mut zskip,
                        &mut eb,
                    )
                };
                if st != SiftStatus::Ok {
                    return Err(err_from_buf(st, &eb));
                }
            }
            if zskip {
                stats.granules_zone_skipped += 1;
                continue;
            }
            let mut skipped = false;
            if !skip.is_null() && !sq.is_null() {
                for k in 0..(npred as usize) {
                    // SAFETY: `k < npred`.
                    let sqk = unsafe { *sq.add(k) };
                    if sqk.is_null() {
                        continue;
                    }
                    // SAFETY: `k < npred`.
                    let p = unsafe { &*pred.add(k) };
                    if pr_has_exc(prr, at, p.col, p.op == (SIFT_COLOP_KEY_EXISTS as i32)) {
                        continue;
                    }
                    // SAFETY: `zones[k]` is null or holds `ng` zones.
                    let zk = unsafe { *zones.add(k) };
                    // SAFETY: `at < ng`.
                    let no_nulls = !zk.is_null() && unsafe { (*zk.add(at as usize)).nnull == 0 };
                    let mut kind: c_int = 0;
                    let mut res: c_int = 0;
                    let mut eb = SiftErrBuf::zeroed();
                    // SAFETY: probes skip index under SIFT_HOST_TRY.
                    let st = unsafe {
                        sift_f2d_skip_probe_kind_try(
                            index, part_void, skip, sqk, at, no_nulls, &mut kind, &mut res, &mut eb,
                        )
                    };
                    if st != SiftStatus::Ok {
                        return Err(err_from_buf(st, &eb));
                    }
                    if res == SIFT_SKIP_PRUNE {
                        // SAFETY: classifies skip index kind.
                        if unsafe { sift_f2d_skip_kind_is_bloom(kind) } {
                            stats.granules_bloom_skipped += 1;
                        } else {
                            stats.granules_skip_skipped += 1;
                        }
                        skipped = true;
                        break;
                    }
                }
            }
            if skipped {
                continue;
            }
            // SAFETY: outputs winning granule.
            unsafe {
                *g_out = at;
                *has_out = true;
            }
            return Ok(());
        }
        Ok(())
    })
}
