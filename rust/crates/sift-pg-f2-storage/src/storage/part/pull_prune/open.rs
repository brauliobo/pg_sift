use super::*;
use crate::f2::storage::meta::key_marks::HeldKeyMarks;
use sift_pg_base::pg::mem::alloc_typed;
pub unsafe fn sift_rs_f2_pull_prune_open(
    prr: &mut CSiftF2PullPrune,
    index: &sift_abi::HostRel,
    pin: &mut CSiftF2PartPin,
    cd: Option<&sift_abi::handles::SiftColDeltaPartMap>,
    stats: &mut CSiftF2PullStats,
) -> Result<(), sift_host::SiftError> {
    let cd = cd.map_or(ptr::null(), |c| c.as_ptr().cast_const());
    unsafe {
        let part = pin.part_ptr().cast_const();
        let gdir = pin.granules().as_ptr();
        let phdr = (&*part).hdr();
        let part_ncols = u32::from(phdr.ncols);
        let ng = phdr.ngranules;
        let pgen = phdr.part_gen;
        let npred = prr.npred;
        let pred = prr.pred;
        let nelem = prr.nelem;
        let elem = prr.elem;
        let nzt = prr.nzone_tests;
        let zt = prr.zone_tests;
        let tests = sift_pg_base::guard::opt_slice(zt.cast::<super::abi::CSiftColPrune>(), nzt.max(0) as usize);
        let nleaf = npred + nelem;
        prr.part = part;
        prr.zs = if nzt > 0 { sift_f2d_part_section(part, SEC_ZONES) } else { ptr::null() };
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
            let dm = sift_f2d_pin_daymask_try(index, pin)?;
            let dm_p = dm.map_or(ptr::null(), ptr::from_ref).cast::<CSiftDaymask>();
            prr.daymask = dm_p;
            if !dm_p.is_null() && npred > 0 {
                let dm_col = c_int::from((&*dm_p).col);
                let mut dm_use = false;
                let mut dm_lo = 0i64;
                let mut dm_hi = 0i64;
                if !sift_f2_time_window_leaf(dm_col, pred, npred, &mut dm_use, &mut dm_lo, &mut dm_hi) {
                    dm_use = false;
                }
                prr.dm_use = dm_use;
                prr.dm_lo = dm_lo;
                prr.dm_hi = dm_hi;
            }
        }
        let marks = if npred > 0 || nzt > 0 {
            let f = sift_f2_rel(index.as_ptr());
            crate::f2::storage::part::marks::sift_rs_part_key_marks(index, &*part, &*f.cast())?
                .and_then(HeldKeyMarks::get)
        } else {
            None
        };
        let zones = alloc_typed::<*mut CZone>(nleaf.max(1) as usize, true)?;
        let zbl = if nzt > 0 { alloc_typed::<*mut CZone>(part_ncols as usize, true)? } else { ptr::null_mut() };
        prr.zones = zones;
        prr.zone_by_leaf = zbl;
        let entries = if nleaf + nzt > 0 { sift_f2d_pin_exc_try(index, pin)? } else { &[] };
        let sch = schema_of(index)?;
        let sc_ncols = sch.ncols_raw();
        let mut pruned_leaf = vec![false; sc_ncols.max(1) as usize];
        let predicates = sift_pg_base::guard::opt_slice(pred, npred as usize);
        let elements = sift_pg_base::guard::opt_slice(elem, nelem as usize);
        let leaves = predicates.iter().chain(elements).map(|p| p.col);
        for col in leaves.clone() {
            if col >= 0 && (col as usize) < pruned_leaf.len() {
                pruned_leaf[col as usize] = true;
            }
        }
        if nzt > 0 {
            (crate::host::bindings().agg.sift_f2_prune_leaves)(tests, &mut pruned_leaf);
        }
        if !prr.daymask.is_null() {
            let dm_col = usize::from((&*prr.daymask).col);
            if dm_col < pruned_leaf.len() {
                pruned_leaf[dm_col] = true;
            }
        }
        if let Some(marks) = marks.filter(|marks| marks.has_sub()) {
            if marks.sub_time_col() > 0 {
                let tcol = usize::from(marks.sub_time_col() - 1);
                if tcol < pruned_leaf.len() {
                    pruned_leaf[tcol] = true;
                }
            }
            let f = sift_f2_rel(index.as_ptr());
            let spec = &(&*f).spec;
            for &key in sift_pg_base::guard::opt_slice(spec.sort_cols, spec.nsort.max(0) as usize) {
                let kcol = usize::from(key);
                if kcol < pruned_leaf.len() {
                    pruned_leaf[kcol] = true;
                }
            }
        }
        let cx = <sift_pg_base::pg::McxtRef<'_> as sift_pg_base::pg::McxtOps>::from_raw(
            sift_pg_base::pg::xact::current_context(),
        );
        let map = cd.cast::<crate::manifest::col_delta_overlay::CSiftColDeltaPartMap>().as_ref();
        let pruned = &pruned_leaf[..sc_ncols as usize];
        let patches = sift_rs_cdi_exceptions(map, &[], pruned, cx)?;
        let merged = if entries.is_empty() { patches } else { sift_rs_cdi_exceptions(map, entries, pruned, cx)? };
        let exc = if merged.is_empty() { ptr::null() } else { merged.as_ptr() };
        let nexc = merged.len() as c_int;
        prr.exc = exc;
        prr.nexc = nexc;
        prr.patch = if patches.is_empty() { ptr::null() } else { patches.as_ptr() };
        prr.npatch = patches.len() as c_int;
        let zone_slots = sift_pg_base::guard::opt_slice_mut(zones, nleaf as usize);
        let by_leaf = sift_pg_base::guard::opt_slice_mut(zbl, part_ncols as usize);
        for (slot, leaf) in zone_slots.iter_mut().zip(leaves) {
            let zp = crate::storage::part::pin_scan::sift_rs_f2_pin_zones(index, pin, leaf)?
                .map_or(ptr::null_mut(), |zones| zones.as_ptr().cast_mut());
            *slot = zp;
            if !zbl.is_null() && leaf >= 0 && (leaf as u32) < part_ncols && by_leaf[leaf as usize].is_null() {
                by_leaf[leaf as usize] = zp;
            }
        }
        if !zbl.is_null() {
            let mut leaves = vec![false; part_ncols.max(1) as usize];
            (crate::host::bindings().agg.sift_f2_prune_leaves)(tests, &mut leaves);
            for (leaf, &want) in leaves.iter().enumerate().take(part_ncols as usize) {
                if want && by_leaf[leaf].is_null() {
                    let zp = crate::storage::part::pin_scan::sift_rs_f2_pin_zones(index, pin, leaf as c_int)?
                        .map_or(ptr::null_mut(), |zones| zones.as_ptr().cast_mut());
                    by_leaf[leaf] = zp;
                }
            }
        }
        let edn = alloc_typed::<bool>(nelem.max(1) as usize, true)?;
        prr.elem_dict_none = edn;
        for (element, slot) in elements.iter().zip(sift_pg_base::guard::opt_slice_mut(edn, elements.len())) {
            sift_f2d_elem_dict_none_try(index, part, element, slot)?;
        }
        let mut nspans: c_int = 0;
        if npred == 0 {
            nspans = c_int::from(ng > 0);
            prr.spans.items = prr.spans.local.as_mut_ptr();
            prr.spans.local[0] = [0, ng];
        } else {
            let f = sift_f2_rel(index.as_ptr());
            let keys_ptr = ptr::from_ref(&prr.keys);
            let plan_ptr = ptr::from_ref(&prr.plan).cast::<u8>();
            let spans_ptr = ptr::from_mut(&mut prr.spans);
            sift_pg_base::guard::call_host(|err| {
                sift_rs_f2_granule_spans(SiftRsF2GranuleSpansArgs {
                    rel: index.as_ptr(),
                    part,
                    f: f.cast(),
                    ks: keys_ptr,
                    plan: plan_ptr.cast(),
                    out: spans_ptr,
                    cx: ptr::null_mut(),
                    n_out: &mut nspans,
                    err,
                })
            })?;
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
                router.cast::<crate::storage::cube::scope::SiftScopeRouter>().as_ref(),
                pgen,
                sift_pg_base::view::counted_mut(items, nspans),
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
            let pcf = alloc_typed::<u8>(cf_bytes, false)?.cast::<CSiftCfiltPred>();
            sift_pg_base::guard::copy_opt(cf, pcf, npred.max(0) as usize);
            prr.part_cf = pcf;
            let cfilt_ok = crate::storage::build::scan::part_cfilt_impl(
                index,
                part,
                ptr::from_ref(sch).cast(),
                exc,
                nexc,
                pred,
                npred,
                cf_ok,
                pcf.cast(),
            )?;
            if !cfilt_ok {
                stats.granules_dict_skipped += i64::from(kept);
                prr.nspans = 0;
                return Ok(());
            }
            if let Some(reader) = crate::storage::part::skip_probe::open_skip_reader(index, &*part)? {
                let skip = reader.leak();
                prr.skip = ptr::from_mut(skip).cast();
                let sq = alloc_typed::<*mut c_void>(npred as usize, true)?;
                prr.sq = sq;
                let cols = sch.cols_ptr();
                let psets = prr.psets.cast::<u8>();
                for k in 0..(npred as usize) {
                    let pk = pred.add(k);
                    let cdef = cols.add((&*pk).col as usize).cast();
                    let pdict = (*pcf.add(k)).part;
                    let pset = psets.add(k * SIFT_PRED_SET_SIZE);
                    let query = crate::f2::storage::part::skip_probe::sift_rs_skip_query(
                        skip,
                        &*cdef,
                        &*pk,
                        pdict.cast::<crate::storage::abi::base::CDictPredCache>().as_ref(),
                        pset.cast::<sift_abi::handles::SiftPredSet>().as_ref(),
                    )?;
                    *sq.add(k) = query.map_or(ptr::null_mut(), |q| q.into_raw().cast());
                }
            }
        }
        Ok(())
    }
}
pub unsafe fn sift_f2_pull_prune_range(prr: &mut CSiftF2PullPrune, lo: u32, hi: u32) {
    let nspans = prr.nspans.max(0) as usize;
    let items = prr.spans.items;
    let sp =
        if nspans == 0 || items.is_null() { &[] } else { unsafe { sift_pg_base::guard::opt_slice(items, nspans) } };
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
        let cols = schema_of(&*pr.index)?.cols_ptr();
        let npred = pr.npred;
        let pred = pr.pred;
        let elem = pr.elem;
        let zones = sift_pg_base::guard::opt_slice(pr.zones, (from + n) as usize);
        let psets = pr.psets.cast::<u8>();
        for k in from..(from + n) {
            let p = if k < npred { pred.add(k as usize) } else { elem.add((k - npred) as usize) };
            let zk = zones[k as usize];
            if zk.is_null() {
                continue;
            }
            let pr_ref = &*p;
            let exc = pr_has_exc(pr, g, pr_ref.col, pr_ref.op == (SIFT_COL_CMP_KEY_EXISTS as i32));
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
/// The next granule that the filters do not rule out.
pub unsafe fn sift_rs_f2_pull_prune_next(
    prr: &mut CSiftF2PullPrune,
    stats: &mut CSiftF2PullStats,
) -> Result<Option<u32>, sift_host::SiftError> {
    unsafe {
        let nspans = prr.nspans;
        let items = prr.spans.items;
        let end = prr.end;
        let router = prr.router;
        let part = prr.part;
        let pgen =
            sift_pg_col::host::types::OpenPart::borrow(part).map(crate::storage::abi::PartViewRef::from)?.part_gen();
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
        let zs = prr.zs;
        let zbl = prr.zone_by_leaf.cast::<*const CZone>();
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
                    router.cast::<crate::storage::cube::scope::SiftScopeRouter>().as_ref(),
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
                let dm_col = c_int::from((&*dm).col);
                if !pr_has_exc(prr, at, dm_col, true)
                    && !pr_has_exc(prr, at, dm_col, false)
                    && !crate::f2::storage::meta::daymask::sift_daymask_overlaps(
                        dm.cast::<crate::storage::meta::daymask::SiftDaymaskC>().as_ref(),
                        at,
                        dm_lo,
                        dm_hi,
                    )
                {
                    zskip = true;
                }
            }
            if !zskip
                && nzt > 0
                && let Some(dmr) = dm.as_ref()
                && subgran::daymask_zone_tests_skip(prr, dmr, at)
            {
                zskip = true;
            }
            if !zskip && nzt > 0 {
                let view = prr.view();
                let schema = schema_of(view.index)?;
                zskip = sift_pg_base::pg::pg_try_call(|| {
                    (crate::host::bindings().agg.sift_f2_prune_exclude_part)(
                        view.index,
                        view.zone_tests,
                        &*ptr::from_ref(schema).cast(),
                        &*part,
                        zs.cast::<crate::storage::abi::base::CSecDirEntry>().as_ref(),
                        sift_pg_base::guard::opt_slice(zbl.cast(), usize::from((&*part).hdr().ncols)),
                        at,
                        nrows,
                        view.exc,
                    )
                })??;
            }
            if zskip {
                stats.granules_zone_skipped += 1;
                continue;
            }
            let mut skipped = false;
            if !skip.is_null() && !sq.is_null() {
                for (k, &sqk) in sift_pg_base::guard::opt_slice(sq, npred.max(0) as usize).iter().enumerate() {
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
                    sift_f2d_skip_probe_kind_try(
                        sift_pg_base::pg::held(index),
                        part,
                        skip,
                        sqk,
                        at,
                        no_nulls,
                        &mut kind,
                        &mut res,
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
            return Ok(Some(at));
        }
        Ok(None)
    }
}
