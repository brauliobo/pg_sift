use super::*;
pub unsafe fn sift_rs_f2_pull_prune_open(
    pr: *mut CSiftF2PullPrune,
    index: *mut sift_abi::HostRel,
    pin: *mut CSiftF2PartPin,
    cd: *const c_void,
    st_ptr: *mut CSiftF2PullStats,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let (pinr, prr, stats) = (
            &*pin.cast::<CSiftF2PartPin>(),
            &mut *pr.cast::<CSiftF2PullPrune>(),
            &mut *st_ptr.cast::<CSiftF2PullStats>(),
        );
        let part = pinr.part.cast_const();
        let gdir = pinr.gdir.cast_const();
        let phdr = &(*part).hdr;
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
            sift_f2d_part_section(part, SEC_ZONES)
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
        if npred > 0 || nzt > 0 {
            let mut dm = ptr::null();
            sift_f2d_pin_daymask_try(index, pin, &mut dm)?;
            let dm_p = dm.cast::<CSiftDaymask>();
            prr.daymask = dm_p;
            if !dm_p.is_null() && npred > 0 {
                let dm_col = c_int::from((*dm_p).col);
                let mut dm_use = false;
                let mut dm_lo = 0i64;
                let mut dm_hi = 0i64;
                if !sift_f2_time_window_leaf(
                    dm_col,
                    pred,
                    npred,
                    &mut dm_use,
                    &mut dm_lo,
                    &mut dm_hi,
                ) {
                    dm_use = false;
                }
                prr.dm_use = dm_use;
                prr.dm_lo = dm_lo;
                prr.dm_hi = dm_hi;
            }
        }
        let mut km_ptr = ptr::null::<crate::f2::storage::meta::key_marks::SiftKeyMarksC>();
        if npred > 0 || nzt > 0 {
            let f = sift_f2d_f2_rel(index);
            let mut km_void = ptr::null();
            crate::f2::storage::part::marks::sift_rs_part_key_marks(
                index,
                part,
                f.cast(),
                &mut km_void,
            )?;
            km_ptr = km_void.cast();
        }
        let zones = pg_alloc(
            ptr::null_mut(),
            (nleaf.max(1) as usize) * core::mem::size_of::<*mut CZone>(),
            true,
        )
        .cast::<*mut CZone>();
        let zbl = if nzt > 0 {
            pg_alloc(
                ptr::null_mut(),
                (part_ncols as usize) * core::mem::size_of::<*mut CZone>(),
                true,
            )
            .cast::<*mut CZone>()
        } else {
            ptr::null_mut()
        };
        prr.zones = zones;
        prr.zone_by_leaf = zbl;
        let mut nexc: c_int = 0;
        let mut exc = ptr::null();
        if nleaf + nzt > 0 {
            sift_f2d_pin_exc_try(index, pin, &mut nexc, &mut exc)?;
        }
        let schema_void = sift_f2d_col_rel_schema(index);
        let sch = &*schema_void;
        let sc_ncols = sch.ncols;
        let mut pruned_leaf = vec![false; sc_ncols.max(1) as usize];
        for k in 0..nleaf {
            let col = if k < npred {
                (*pred.add(k as usize)).col
            } else {
                (*elem.add((k - npred) as usize)).col
            };
            if col >= 0 && (col as usize) < pruned_leaf.len() {
                pruned_leaf[col as usize] = true;
            }
        }
        if nzt > 0 {
            sift_f2d_prune_leaves(zt.cast(), nzt, pruned_leaf.as_mut_ptr());
        }
        if !prr.daymask.is_null() {
            let dm_col = usize::from((*prr.daymask).col);
            if dm_col < pruned_leaf.len() {
                pruned_leaf[dm_col] = true;
            }
        }
        if !km_ptr.is_null() && (*km_ptr).has_sub {
            if (*km_ptr).sub_time_col > 0 {
                let tcol = usize::from((*km_ptr).sub_time_col - 1);
                if tcol < pruned_leaf.len() {
                    pruned_leaf[tcol] = true;
                }
            }
            let f = sift_f2d_f2_rel(index);
            let spec = &(*f).spec;
            for k in 0..(spec.nsort.max(0) as usize) {
                let kcol = usize::from(*spec.sort_cols.add(k));
                if kcol < pruned_leaf.len() {
                    pruned_leaf[kcol] = true;
                }
            }
        }
        let mut npatch: c_int = 0;
        let mut patch = ptr::null();
        sift_f2d_cdi_exceptions_try(
            cd,
            ptr::null(),
            0,
            pruned_leaf.as_ptr(),
            sc_ncols,
            &mut npatch,
            &mut patch,
        )?;
        sift_f2d_cdi_exceptions_try(
            cd,
            exc,
            nexc,
            pruned_leaf.as_ptr(),
            sc_ncols,
            &mut nexc,
            &mut exc,
        )?;
        prr.exc = exc;
        prr.nexc = nexc;
        prr.patch = patch;
        prr.npatch = npatch;
        for k in 0..nleaf {
            let leaf = if k < npred {
                (*pred.add(k as usize)).col
            } else {
                (*elem.add((k - npred) as usize)).col
            };
            let mut zp = ptr::null_mut();
            let _zeb = SiftErrBuf::default();
            sift_f2d_pin_zones_try(index, pin.cast(), leaf, &mut zp)?;
            *zones.add(k as usize) = zp;
            if !zbl.is_null()
                && leaf >= 0
                && (leaf as u32) < part_ncols
                && (*zbl.add(leaf as usize)).is_null()
            {
                *zbl.add(leaf as usize) = zp;
            }
        }
        if !zbl.is_null() {
            let mut leaves = vec![false; part_ncols.max(1) as usize];
            sift_f2d_prune_leaves(zt.cast(), nzt, leaves.as_mut_ptr());
            for (leaf, &want) in leaves.iter().enumerate().take(part_ncols as usize) {
                if want && (*zbl.add(leaf)).is_null() {
                    let mut zp = ptr::null_mut();
                    let _zeb = SiftErrBuf::default();
                    sift_f2d_pin_zones_try(index, pin.cast(), leaf as c_int, &mut zp)?;
                    *zbl.add(leaf) = zp;
                }
            }
        }
        let edn = pg_alloc(ptr::null_mut(), nelem.max(1) as usize, true).cast::<bool>();
        prr.elem_dict_none = edn;
        for k in 0..(nelem as usize) {
            let mut none = false;
            let _eb = SiftErrBuf::default();
            sift_f2d_elem_dict_none_try(index, part, elem.add(k), &mut none)?;
            *edn.add(k) = none;
        }
        let mut nspans: c_int = 0;
        if npred == 0 {
            nspans = c_int::from(ng > 0);
            prr.spans.items = prr.spans.local.as_mut_ptr();
            prr.spans.local[0] = [0, ng];
        } else {
            let f = sift_f2d_f2_rel(index);
            let keys_ptr = ptr::from_ref(&prr.keys);
            let plan_ptr = ptr::from_ref(&prr.plan).cast::<u8>();
            let spans_ptr = ptr::from_mut(&mut prr.spans);
            let mut seb = SiftErrBuf::default();
            let sst = sift_rs_f2_granule_spans(SiftRsF2GranuleSpansArgs {
                rel: index,
                part,
                f: f.cast(),
                ks: keys_ptr,
                plan: plan_ptr.cast(),
                out: spans_ptr,
                cx: ptr::null_mut(),
                n_out: &mut nspans,
                err: &mut seb,
            });
            sift_pg_base::pg::error::check_status(sst, &seb)?;
        }
        prr.nspans = nspans;
        let items = prr.spans.items;
        let mut kept = 0u32;
        for &sp in sift_pg_base::guard::opt_slice(items, nspans.max(0) as usize) {
            kept += sp[1] - sp[0];
        }
        stats.granules_key_skipped += i64::from(ng - kept);
        let router = prr.router;
        if !router.is_null() {
            nspans = crate::f2::storage::cube::scope::sift_scope_router_filter_spans(
                router.cast(),
                pgen,
                items,
                nspans,
            );
            prr.nspans = nspans;
            let mut after = 0u32;
            for &sp in sift_pg_base::guard::opt_slice(items, nspans.max(0) as usize) {
                after += sp[1] - sp[0];
            }
            stats.granules_router_skipped += i64::from(kept - after);
            kept = after;
        }
        if npred > 0 && kept > 0 {
            let cf = prr.cf.cast_const();
            let cf_ok = prr.cf_ok.cast_const();
            let cf_bytes = (npred as usize) * core::mem::size_of::<CSiftCfiltPred>();
            let pcf = pg_alloc(ptr::null_mut(), cf_bytes, false).cast::<CSiftCfiltPred>();
            ptr::copy_nonoverlapping(cf, pcf, npred as usize);
            prr.part_cf = pcf;
            let mut cfilt_ok = false;
            let _eb = SiftErrBuf::default();
            sift_f2d_part_cfilt_try(
                index,
                part,
                schema_void.cast(),
                exc,
                nexc,
                pred,
                npred,
                cf_ok,
                pcf.cast(),
                &mut cfilt_ok,
            )?;
            if !cfilt_ok {
                stats.granules_dict_skipped += i64::from(kept);
                prr.nspans = 0;
                return Ok(());
            }
            let mut skip = ptr::null_mut();
            let _skeb = SiftErrBuf::default();
            sift_f2d_skip_open_try(index, part, &mut skip)?;
            prr.skip = skip;
            if !skip.is_null() {
                let sq = pg_alloc(
                    ptr::null_mut(),
                    (npred as usize) * core::mem::size_of::<usize>(),
                    true,
                )
                .cast::<*mut c_void>();
                prr.sq = sq;
                let cols = sch.cols;
                let psets = prr.psets.cast::<u8>();
                for k in 0..(npred as usize) {
                    let pk = pred.add(k);
                    let cdef = cols.add((*pk).col as usize).cast();
                    let pdict = (*pcf.add(k)).part;
                    let pset = psets.add(k * SIFT_PRED_SET_SIZE).cast();
                    let mut sqk = ptr::null_mut();
                    let mut qeb = SiftErrBuf::default();
                    let qst = sift_f2d_skip_query_try(
                        skip,
                        cdef,
                        pk,
                        pdict.cast(),
                        pset,
                        &mut sqk,
                        &mut qeb,
                    );
                    sift_pg_base::pg::error::check_status(qst, &qeb)?;
                    *sq.add(k) = sqk;
                }
            }
        }
        Ok(())
    }
}
pub unsafe fn sift_f2_pull_prune_range(pr: *mut CSiftF2PullPrune, lo: u32, hi: u32) {
    let prr = unsafe { &mut *pr.cast::<CSiftF2PullPrune>() };
    let nspans = prr.nspans.max(0) as usize;
    let items = prr.spans.items;
    let sp = if nspans == 0 || items.is_null() {
        &[]
    } else {
        unsafe { slice::from_raw_parts(items, nspans) }
    };
    prr.span = sp.partition_point(|s| s[1] <= lo) as c_int;
    prr.next = lo;
    prr.end = hi;
}
pub(super) fn zones_rule_out(
    pr: &CSiftF2PullPrune,
    from: c_int,
    n: c_int,
    g: u32,
    nrows: u32,
) -> Result<bool, sift_host::SiftError> {
    unsafe {
        let cols = (*sift_f2d_col_rel_schema(pr.index)).cols;
        let npred = pr.npred;
        let pred = pr.pred;
        let elem = pr.elem;
        let zones = pr.zones;
        let psets = pr.psets.cast::<u8>();
        for k in from..(from + n) {
            let p = if k < npred {
                pred.add(k as usize)
            } else {
                elem.add((k - npred) as usize)
            };
            let zk = *zones.add(k as usize);
            if zk.is_null() {
                continue;
            }
            let pr_ref = &*p;
            let exc = pr_has_exc(
                pr,
                g,
                pr_ref.col,
                pr_ref.op == (SIFT_COL_CMP_KEY_EXISTS as i32),
            );
            let cdef = cols.add(pr_ref.col as usize).cast();
            let pset = psets.add((k as usize) * SIFT_PRED_SET_SIZE).cast();
            let mut verdict: c_int = 0;
            sift_f2d_zone_verdict_try(cdef, p, zk.add(g as usize), nrows, exc, pset, &mut verdict)?;
            if verdict == Z_NONE {
                return Ok(true);
            }
        }
        Ok(false)
    }
}
pub unsafe fn sift_rs_f2_pull_prune_next(
    pr: *mut CSiftF2PullPrune,
    g_out: &mut u32,
    st_ptr: *mut CSiftF2PullStats,
    has_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let (prr, stats) = {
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
        let pgen = (*part).hdr.part_gen;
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
            let sp = *items.add(span as usize);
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
            if !router.is_null()
                && !crate::f2::storage::cube::scope::sift_scope_router_wants(
                    router.cast(),
                    pgen,
                    at,
                )
            {
                stats.granules_router_skipped += 1;
                continue;
            }
            let nrows = u32::from((*dir.add(at as usize)).nrows);
            let mut zskip = zones_rule_out(prr, 0, npred, at, nrows)?;
            if !zskip && dm_use && !dm.is_null() {
                let dm_col = c_int::from((*dm).col);
                if !pr_has_exc(prr, at, dm_col, true)
                    && !pr_has_exc(prr, at, dm_col, false)
                    && !crate::f2::storage::meta::daymask::sift_daymask_overlaps(
                        dm.cast(),
                        at,
                        dm_lo,
                        dm_hi,
                    )
                {
                    zskip = true;
                }
            }
            if !zskip && nzt > 0 && !dm.is_null() && subgran::daymask_zone_tests_skip(prr, dm, at) {
                zskip = true;
            }
            if !zskip && nzt > 0 {
                let schema = sift_f2d_col_rel_schema(index);
                let _eb = SiftErrBuf::default();
                sift_f2d_prune_exclude_part_try(
                    index,
                    zt.cast(),
                    nzt,
                    schema,
                    part,
                    zs,
                    zbl,
                    at,
                    nrows,
                    exc,
                    nexc,
                    &mut zskip,
                )?;
            }
            if zskip {
                stats.granules_zone_skipped += 1;
                continue;
            }
            let mut skipped = false;
            if !skip.is_null() && !sq.is_null() {
                for (k, &sqk) in sift_pg_base::guard::opt_slice(sq, npred as usize)
                    .iter()
                    .enumerate()
                {
                    if sqk.is_null() {
                        continue;
                    }
                    let p = &*pred.add(k);
                    if pr_has_exc(prr, at, p.col, p.op == (SIFT_COL_CMP_KEY_EXISTS as i32)) {
                        continue;
                    }
                    let zk = *zones.add(k);
                    let no_nulls = !zk.is_null() && (*zk.add(at as usize)).nnull == 0;
                    let mut kind: c_int = 0;
                    let mut res: c_int = 0;
                    let _eb = SiftErrBuf::default();
                    sift_f2d_skip_probe_kind_try(
                        index, part, skip, sqk, at, no_nulls, &mut kind, &mut res,
                    )?;
                    if res == SIFT_SKIP_PRUNE {
                        if sift_f2d_skip_kind_is_bloom(kind) {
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
            *g_out = at;
            *has_out = true;
            return Ok(());
        }
        Ok(())
    }
}
