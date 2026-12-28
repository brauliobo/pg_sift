use crate::abi::pg_leaves::{list_len, list_nth_ptr};
use crate::abi::spec::{CSiftAggExplainStats, CSiftAggSpec};
use crate::group::summary::{
    sift_agg_group_budget, sift_agg_group_bytes, sift_agg_group_spill_parts,
    sift_agg_group_spill_stats,
};
use crate::host::{explain_group, explain_int, explain_text};
use crate::shared::externs as pg;
use crate::two::abi::{
    CTwoStateTail, SIFT_AGG_XELEM_COLS, TWO_DIM_ANTI, TWO_DIM_INNER, TWO_DIM_LEFT, TWO_DIM_SEMI,
    TWO_DIM_SPINE_LEFT, pg_bms_is_member, pg_exec_proc_node, pg_hash_next, pg_hash_probe_each,
    state_tail,
};
use crate::two::fold::{TwoFold, sift_two_fold_cells};
use crate::two::hash::{
    CTwoHash, sift_two_hash_close, sift_two_hash_left, sift_two_hash_nrows, sift_two_hash_spilled,
    sift_two_hash_unmatched,
};
use crate::two::join::{
    SiftRsTwoPairElemCheckArgs, SiftRsTwoPartitionArmCohortsArgs, sift_rs_two_fmt_io_mem,
    sift_rs_two_pair_elem_check, sift_rs_two_partition_arm_cohorts,
};
use crate::two::plan_bridges::{
    sift_rs_two_accum_arm_stats, sift_rs_two_add_group_stats, sift_rs_two_explain_has_stats,
    sift_rs_two_star_dims_compat, sift_two_xdim_keys_match,
};
use crate::two::plan_exports::{
    SiftRsTwoPairRollupAggOkArgs, SiftRsTwoPairRollupMetaOkArgs, sift_rs_two_pair_rollup_agg_ok,
    sift_rs_two_pair_rollup_meta_ok,
};
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::{
    PgBitmapset, PgCustomScanState, PgExecutorState, PgExplainState, SiftErrBuf, SiftStatus,
};
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_pg_base::pg::frame::pg_rs_call;
pub unsafe fn two_fold_pair(
    st_ptr: *mut PgCustomScanState,
    fold: *mut TwoFold,
    cell: *mut c_void,
    sp: *mut sift_abi::handles::SiftAggSpec,
    eb: *mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    unsafe {
        let st = state_tail(st_ptr);
        if !st.post.is_null() {
            let mut qualifies = false;
            super::abi::check(pg::sift_two_pg_qual(
                &mut qualifies,
                st.post.cast(),
                st.post_cx.cast(),
                cell.cast(),
                sp.cast(),
                eb,
            ))?;
            if !qualifies {
                return Ok(());
            }
        }
        super::abi::check(super::fold::sift_rs_two_fold_cell(
            fold,
            cell,
            sp.cast(),
            eb,
        ))
    }
}
struct TwoSpillEmit {
    st: *mut PgCustomScanState,
    fold: *mut TwoFold,
    err_st: SiftStatus,
    eb: *mut SiftErrBuf,
}
unsafe extern "C" fn fold_spilled_pair(
    arg: *mut c_void,
    cell: *mut sift_abi::HostSlot,
    sp: *mut sift_abi::HostSlot,
) {
    unsafe {
        let se = &mut *arg.cast::<TwoSpillEmit>();
        if se.err_st != SiftStatus::Ok {
            return;
        }
        if let Err(st) = two_fold_pair(se.st, se.fold, cell.cast(), sp.cast(), se.eb) {
            se.err_st = st;
        }
    }
}
pub unsafe fn two_fold_unmatched(
    st_ptr: *mut PgCustomScanState,
    fold: *mut TwoFold,
    hash: *mut CTwoHash,
    eb: *mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    unsafe {
        let st = state_tail(st_ptr);
        let arm0 = list_nth_ptr(st.arms, 0);
        let null_slot =
            { super::abi::output(|slot| pg::sift_two_pg_null_slot(arm0.cast(), slot, eb)) }?;
        let none = null_slot;
        let mut res = Ok(());
        loop {
            let sp = sift_two_hash_unmatched(hash);
            if sp.is_null() {
                break;
            }
            if let Err(s) = { two_fold_pair(st_ptr, fold, none.cast(), sp.cast(), eb) } {
                res = Err(s);
                break;
            }
        }
        let _ = super::ops::drop_slot(none.cast())
            .map_err(|e| crate::guard::write_error(ptr::null_mut(), &e));
        res
    }
}
pub unsafe fn two_fold_hashed(
    st_ptr: *mut PgCustomScanState,
    fold: *mut TwoFold,
    hash: *mut CTwoHash,
    eb: *mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    unsafe {
        let st = state_tail(st_ptr);
        let narms = list_len(st.arms);
        if sift_two_hash_spilled(hash) {
            let arm0 = if narms > 0 {
                list_nth_ptr(st.arms, 0)
            } else {
                ptr::null_mut()
            };
            for i in 0..narms {
                let arm = list_nth_ptr(st.arms, i);
                while let Some(cell) = { pg_exec_proc_node(arm, eb) }? {
                    super::abi::check(crate::two::hash::sift_r3_th_put_cell_pg(
                        hash,
                        cell.cast(),
                        &mut *eb,
                    ))?;
                }
            }
            let mut se = TwoSpillEmit {
                st: st_ptr,
                fold,
                err_st: SiftStatus::Ok,
                eb,
            };
            super::abi::check(pg::sift_two_pg_spill(
                hash.cast(),
                arm0.cast(),
                (fold_spilled_pair as *const ()).cast_mut().cast(),
                (&raw mut se).cast(),
                eb,
            ))?;
            return if se.err_st == SiftStatus::Ok {
                Ok(())
            } else {
                Err(se.err_st)
            };
        }
        if !sift_two_hash_spilled(hash)
            && sift_two_hash_nrows(hash) == 0
            && !sift_two_hash_left(hash)
        {
            return Ok(());
        }
        for i in 0..narms {
            let arm = list_nth_ptr(st.arms, i);
            while let Some(cell) = { pg_exec_proc_node(arm, eb) }? {
                {
                    pg_hash_probe_each(hash, cell, eb, |sp| {
                        two_fold_pair(st_ptr, fold, cell.cast(), sp.cast(), eb)
                    })
                }?;
            }
        }
        if sift_two_hash_left(hash) {
            { two_fold_unmatched(st_ptr, fold, hash, eb) }?;
        }
        Ok(())
    }
}
unsafe fn store_dim(
    st: &CTwoStateTail,
    d: c_int,
    sp: *mut sift_abi::handles::SiftAggSpec,
    eb: *mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    unsafe {
        super::ops_exec::store_dimension(
            st.dim_slot.cast(),
            sp.cast(),
            i64::from(*st.dim_off.add(d as usize)),
            i64::from(*st.dim_ncols.add(d as usize)),
        )
        .map_err(|e| crate::guard::write_error(eb, &e))
    }
}
unsafe fn probe_dims(
    st_ptr: *mut PgCustomScanState,
    fold: *mut TwoFold,
    hashes: &[*mut CTwoHash],
    cell: *mut c_void,
    d: c_int,
    eb: *mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    unsafe {
        let st = state_tail(st_ptr);
        if d == st.ndims {
            return two_fold_pair(st_ptr, fold, cell, st.dim_slot.cast(), eb);
        }
        let kind = *st.dim_kind.add(d as usize);
        super::abi::check(pg::sift_two_pg_probe(
            st.hash_cx.cast(),
            st.dim_slot.cast(),
            (hashes[d as usize]).cast(),
            cell.cast(),
            eb,
        ))?;
        let next_sp = |eb_inner: *mut SiftErrBuf| -> Result<*mut sift_abi::HostSlot, SiftStatus> {
            pg_hash_next(hashes[d as usize], eb_inner)
        };
        if kind == TWO_DIM_SEMI {
            let sp = next_sp(eb)?;
            if !sp.is_null() {
                { store_dim(st, d, sp.cast(), eb) }?;
                { probe_dims(st_ptr, fold, hashes, cell, d + 1, eb) }?;
            }
            return Ok(());
        }
        if kind == TWO_DIM_ANTI {
            if next_sp(eb)?.is_null() {
                { store_dim(st, d, ptr::null_mut(), eb) }?;
                { probe_dims(st_ptr, fold, hashes, cell, d + 1, eb) }?;
            }
            return Ok(());
        }
        let mut matched = false;
        loop {
            let sp = next_sp(eb)?;
            if sp.is_null() {
                break;
            }
            matched = true;
            { store_dim(st, d, sp.cast(), eb) }?;
            { probe_dims(st_ptr, fold, hashes, cell, d + 1, eb) }?;
        }
        if !matched && kind == TWO_DIM_LEFT {
            { store_dim(st, d, ptr::null_mut(), eb) }?;
            { probe_dims(st_ptr, fold, hashes, cell, d + 1, eb) }?;
        }
        Ok(())
    }
}
pub unsafe fn two_fold_arms(
    st_ptr: *mut PgCustomScanState,
    fold: *mut TwoFold,
    eb: *mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    unsafe {
        let st = state_tail(st_ptr);
        let narms = list_len(st.arms);
        if st.ndims == 0 {
            for i in 0..narms {
                let arm = list_nth_ptr(st.arms, i);
                while let Some(cell) = { pg_exec_proc_node(arm, eb) }? {
                    { two_fold_pair(st_ptr, fold, cell.cast(), ptr::null_mut(), eb) }?;
                }
            }
            return Ok(());
        }
        let (custom_ps, scan_desc) = { super::abi::scan_slots(st_ptr.cast()) }?;
        let dk0 = *st.dim_kind;
        if st.ndims == 1 && (dk0 == TWO_DIM_INNER || dk0 == TWO_DIM_SPINE_LEFT) {
            let new_hash = {
                super::abi::output(|out| {
                    super::hash::sift_rs_two_hash_new(
                        list_nth_ptr(st.dims, 0).cast(),
                        list_nth_ptr(custom_ps.cast(), 0).cast(),
                        st.hash_cx,
                        st.gcx,
                        true,
                        out,
                        &mut *eb,
                    )
                })
            }?;
            let hash = new_hash;
            let res = two_fold_hashed(st_ptr, fold, hash, eb);
            sift_two_hash_close(hash);
            return res;
        }
        let nd = st.ndims as usize;
        let mut hashes: Vec<*mut CTwoHash> = vec![ptr::null_mut(); nd];
        let mut none: *mut c_void = ptr::null_mut();
        let res = (|| -> Result<(), SiftStatus> {
            for (d, slot) in hashes.iter_mut().enumerate() {
                let new_hash = {
                    super::abi::output(|out| {
                        super::hash::sift_rs_two_hash_new(
                            (list_nth_ptr(st.dims, d as c_int)).cast(),
                            (list_nth_ptr(custom_ps.cast(), d as c_int)).cast(),
                            st.hash_cx,
                            st.gcx,
                            false,
                            out,
                            &mut *eb,
                        )
                    })
                }?;
                *slot = new_hash;
            }
            // Empty INNER or SEMI dimension short-circuits before executing arms (matches PG HashJoin).
            for (d, &h) in hashes.iter().enumerate() {
                let kind = *st.dim_kind.add(d);
                if (kind == TWO_DIM_INNER || kind == TWO_DIM_SEMI)
                    && !sift_two_hash_spilled(h)
                    && sift_two_hash_nrows(h) == 0
                {
                    return Ok(());
                }
            }
            for i in 0..narms {
                let arm = list_nth_ptr(st.arms, i);
                let disj = pg_bms_is_member(i, st.disjoint_arms);
                let afold = if disj {
                    let new_fold = {
                        super::direct::new_fold(
                            st.spec,
                            st.inputs,
                            st.fold_cx,
                            st.gcx,
                            scan_desc.cast(),
                        )
                        .map_err(|e| crate::guard::write_error(eb, &e))
                    }?;
                    new_fold
                } else {
                    fold
                };
                {
                    super::ops::clear_slot(st.dim_slot.cast())
                        .map_err(|e| crate::guard::write_error(eb, &e))
                }?;
                while let Some(probe_slot) = { pg_exec_proc_node(arm, eb) }? {
                    { probe_dims(st_ptr, afold, &hashes, probe_slot.cast(), 0, eb) }?;
                }
                if disj {
                    let folded_group = {
                        super::abi::output(|out| {
                            super::fold::sift_rs_two_fold_finish(afold, out, &mut *eb)
                        })
                    }?;
                    let idx = st.n_arm_groups as usize;
                    *st.arm_groups.add(idx) = folded_group;
                    st.n_arm_groups += 1;
                    st.cells += sift_two_fold_cells(afold);
                    st.disjoint_folds += 1;
                }
            }
            if sift_two_hash_left(hashes[0]) {
                let arm0 = list_nth_ptr(st.arms, 0);
                let null_slot = {
                    super::abi::output(|slot| pg::sift_two_pg_null_slot(arm0.cast(), slot, eb))
                }?;
                none = null_slot.cast();
                {
                    super::ops::clear_slot(st.dim_slot.cast())
                        .map_err(|e| crate::guard::write_error(eb, &e))
                }?;
                loop {
                    let sp = sift_two_hash_unmatched(hashes[0]);
                    if sp.is_null() {
                        break;
                    }
                    { store_dim(st, 0, sp.cast(), eb) }?;
                    { probe_dims(st_ptr, fold, &hashes, none, 1, eb) }?;
                }
            }
            Ok(())
        })();
        if !none.is_null() {
            let _ = super::ops::drop_slot(none.cast())
                .map_err(|e| crate::guard::write_error(ptr::null_mut(), &e));
        }
        for h in hashes {
            if !h.is_null() {
                sift_two_hash_close(h);
            }
        }
        res
    }
}
unsafe fn two_add_group_stats(g: *const c_void, ex: &mut CSiftAggExplainStats, sum_peak: bool) {
    if g.is_null() {
        return;
    }
    let (mut puts, mut bytes) = (0u64, 0u64);
    unsafe {
        sift_agg_group_spill_stats(g.cast(), &mut puts, &mut bytes);
        let parts = sift_agg_group_spill_parts(g.cast());
        let peak = sift_agg_group_bytes(g.cast());
        let budget = sift_agg_group_budget(g.cast());
        sift_rs_two_add_group_stats(ex, puts, bytes, parts, peak, budget, sum_peak);
    }
}
pub unsafe fn two_explain_routes(
    st_ptr: *mut PgCustomScanState,
    es: *mut PgExplainState,
    analyze: bool,
    eb: *mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    let st = unsafe { state_tail(st_ptr) };
    let narms = list_len(st.arms);
    let mut routes = Vec::with_capacity(narms as usize);
    let mut keys = Vec::with_capacity(narms as usize);
    for i in 0..narms {
        let arm = list_nth_ptr(st.arms, i);
        let Some(state) = (unsafe { super::explain::arm_state(arm.cast()) })
            .map_err(|e| unsafe { crate::guard::write_error(eb, &e) })?
        else {
            continue;
        };
        let Some(spec) = (unsafe { state.spec.as_ref() }) else {
            continue;
        };
        let Some(route) = (unsafe {
            spec.route
                .cast::<crate::shared::plan::scope_route_cache::CSiftAggScopeRoute>()
                .as_ref()
        }) else {
            continue;
        };
        if route.keys.is_null() && (!analyze || route.router.is_null()) {
            continue;
        }
        routes.push((route, spec.relid));
        keys.push(sift_agg_two::cohort::ExplainRouteKey {
            eff_oid: if route.summary_oid == 0 {
                spec.relid
            } else {
                route.summary_oid
            },
            ord: route.ord as u32,
            once: route.once,
            has_router: !route.router.is_null(),
            kept: route.kept as u64,
            total: route.total as u64,
        });
    }
    let sel = sift_agg_two::cohort::dedup_explain_routes(&keys, analyze, 16);
    if let Some(&first) = sel.first() {
        let emit_one = |idx: usize| unsafe {
            let (route, relid) = routes[idx];
            crate::abi::pg_leaves::c_try(|| {
                crate::host::sift_agg_scope_route_explain(route, relid, es)
            })
            .map_err(|e| crate::guard::write_error(eb, &e))
        };
        emit_one(first)?;
        if sel.len() > 1 {
            let grp = c"Scope Routes".as_ptr();
            let s1 = unsafe { explain_group(true, es, grp, grp, false, eb) };
            s1.into_result()?;
            for sidx in sel {
                let rlbl = c"Route".as_ptr();
                let s2 = unsafe { explain_group(true, es, rlbl, ptr::null(), true, eb) };
                s2.into_result()?;
                emit_one(sidx)?;
                let s3 = unsafe { explain_group(false, es, rlbl, ptr::null(), true, eb) };
                s3.into_result()?;
            }
            let s4 = unsafe { explain_group(false, es, grp, grp, false, eb) };
            s4.into_result()?;
        }
    }
    Ok(())
}
pub unsafe fn two_explain_arms(
    st_ptr: *mut PgCustomScanState,
    es: *mut PgExplainState,
    text_fmt: bool,
    verbose: bool,
    eb: *mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    unsafe {
        let st = state_tail(st_ptr);
        let mut ex: CSiftAggExplainStats = core::mem::zeroed();
        let mut star_passes = 0u32;
        two_add_group_stats(st.group, &mut ex, true);
        for i in 0..st.n_arm_groups.max(0) as usize {
            two_add_group_stats(*st.arm_groups.add(i), &mut ex, true);
        }
        ex.spill_count += st.inner_spill_count;
        ex.spill_bytes += st.inner_spill_bytes;
        ex.spill_partitions += st.inner_spill_parts;
        ex.peak_mem_bytes = ex.peak_mem_bytes.max(st.inner_peak_bytes);
        ex.budget_mem_bytes = ex.budget_mem_bytes.max(st.inner_budget_bytes);
        let narms = list_len(st.arms);
        for i in 0..narms {
            let arm = list_nth_ptr(st.arms, i);
            {
                if let Some(state) = super::explain::arm_state(arm.cast())
                    .map_err(|e| crate::guard::write_error(eb, &e))?
                {
                    sift_rs_two_accum_arm_stats(&mut ex, &state.stats);
                    star_passes = star_passes.max(state.star_passes);
                    two_add_group_stats(state.group.cast(), &mut ex, false);
                }
            }
        }
        if text_fmt {
            if star_passes > 1 {
                let s = explain_int(
                    es,
                    c"Lookup Passes".as_ptr(),
                    ptr::null(),
                    i64::from(star_passes),
                    eb,
                );
                s.into_result()?;
            }
            if ex.spill_count > 0 || verbose {
                let mut buf = [0; 160];
                {
                    sift_rs_two_fmt_io_mem(
                        ex.peak_mem_bytes,
                        ex.budget_mem_bytes,
                        ex.spill_count,
                        ex.spill_bytes,
                        ex.spill_partitions,
                        buf.as_mut_ptr(),
                        buf.len(),
                    );
                }
                let s = explain_text(es, c"I/O and Memory".as_ptr(), buf.as_ptr(), eb);
                s.into_result()?;
            }
            return Ok(());
        }
        if sift_rs_two_explain_has_stats(&ex) {
            {
                super::explain::explain_aggregate(es, &ex)
                    .map_err(|e| crate::guard::write_error(eb, &e))
            }?;
        }
        Ok(())
    }
}
struct DimCompatCtx {
    x: *const crate::abi::spec::CSiftAggExt,
    y: *const crate::abi::spec::CSiftAggExt,
    pa: *const c_void,
    pb: *const c_void,
    estate: *mut PgExecutorState,
    eb: *mut SiftErrBuf,
}
unsafe fn dim_compat_cb(arg: *mut c_void, d: c_int, j: c_int) -> bool {
    unsafe {
        let c = &*arg.cast::<DimCompatCtx>();
        let xdim = &(*c.x).dim[d as usize];
        let ydim = &(*c.y).dim[j as usize];
        if !{ sift_two_xdim_keys_match(xdim, ydim, true) } {
            return false;
        }
        let mut compatible = false;
        let ok = {
            super::abi::check(pg::sift_two_pg_same_dim(
                &mut compatible,
                i64::from(d),
                i64::from(j),
                c.estate.cast(),
                (c.pa.cast_mut()).cast(),
                (c.pb.cast_mut()).cast(),
                c.eb,
            ))
        }
        .is_ok();
        ok && compatible
    }
}
unsafe fn arms_scan_compatible(a: *const c_void, b: *const c_void, eb: *mut SiftErrBuf) -> bool {
    let mut available = false;
    let mut same_quals = false;
    let mut sources_a = 0;
    let mut sources_b = 0;
    let mut keys_a = 0;
    let mut keys_b = 0;
    let mut estate_addr = 0;
    let mut plan_a = core::ptr::null_mut();
    let mut plan_b = core::ptr::null_mut();
    let mut paths_a = core::ptr::null_mut();
    let mut paths_b = core::ptr::null_mut();
    let mut f = 0;
    let mut summaries = 0;
    let mut ordinals = 0;
    let mut relation_ids = 0;
    let mut index_ids = 0;
    let mut dimensions = 0;
    let failed = unsafe {
        super::abi::check(pg::sift_two_pg_pair_source(
            &mut available,
            &mut same_quals,
            &mut sources_a,
            &mut sources_b,
            &mut keys_a,
            &mut keys_b,
            &mut estate_addr,
            (a.cast_mut()).cast(),
            (b.cast_mut()).cast(),
            &mut plan_a,
            &mut plan_b,
            &mut paths_a,
            &mut paths_b,
            &mut f,
            &mut summaries,
            &mut ordinals,
            &mut relation_ids,
            &mut index_ids,
            &mut dimensions,
        ))
    }
    .is_err();
    if failed || !available {
        return false;
    }
    if !sift_agg_two::exec_plan::arms_scan_meta_compat(
        sift_agg_two::exec_plan::ArmsScanMetaCompatArgs {
            a_nsources: sources_a as c_int,
            b_nsources: sources_b as c_int,
            a_has_star: (f & 1) != 0,
            b_has_star: (f & 2) != 0,
            a_has_marker: (f & 4) != 0,
            b_has_marker: (f & 8) != 0,
            a_has_route: (f & 16) != 0,
            b_has_route: (f & 32) != 0,
            a_route_keys_null: (f & 64) != 0,
            b_route_keys_null: (f & 128) != 0,
            routes_same: (f & 256) != 0,
            a_route_has_next: (f & 512) != 0,
            b_route_has_next: (f & 1024) != 0,
            a_route_summary_oid: (summaries & 0xffff_ffff) as u32,
            b_route_summary_oid: (summaries >> 32) as u32,
            a_route_ord: (ordinals & 0xffff_ffff) as u32,
            b_route_ord: (ordinals >> 32) as u32,
            a_route_once: (f & 2048) != 0,
            b_route_once: (f & 4096) != 0,
            has_multi_fn: (f & 8192) != 0,
            a_has_router: (f & 16384) != 0,
            b_has_router: (f & 32768) != 0,
            a_has_ext: (f & 65536) != 0,
            b_has_ext: (f & 131072) != 0,
            a_index_oid: (relation_ids & 0xffff_ffff) as u32,
            b_index_oid: (relation_ids >> 32) as u32,
            a_heap_oid: (index_ids & 0xffff_ffff) as u32,
            b_heap_oid: (index_ids >> 32) as u32,
            a_group_leaf: keys_a as c_int,
            b_group_leaf: keys_b as c_int,
            a_elem_fn: (dimensions & 0xffff_ffff) as u32,
            b_elem_fn: (dimensions >> 32) as u32,
        },
    ) {
        return false;
    }
    if (f & 1) != 0 {
        let mut ctx = DimCompatCtx {
            x: plan_a.cast(),
            y: plan_b.cast(),
            pa: paths_a,
            pb: paths_b,
            estate: estate_addr as usize as *mut PgExecutorState,
            eb,
        };
        let npa = list_len(ctx.pa.cast());
        let npb = list_len(ctx.pb.cast());
        if !unsafe {
            sift_rs_two_star_dims_compat(
                ctx.x,
                ctx.y,
                npa,
                npb,
                (&raw mut ctx).cast(),
                dim_compat_cb,
            )
        } {
            return false;
        }
    }
    same_quals
}
struct ArmsCompatCtx {
    ists: *const *mut c_void,
    eb: *mut SiftErrBuf,
}
unsafe fn arms_compat_cb(arg: *mut c_void, rep: c_int, arm: c_int) -> bool {
    unsafe {
        let c = &*arg.cast::<ArmsCompatCtx>();
        arms_scan_compatible(*c.ists.add(rep as usize), *c.ists.add(arm as usize), c.eb)
    }
}
#[derive(Debug)]
pub struct TwoPartitionCohortsInnerArgs {
    pub order: *const c_int,
    pub nord: c_int,
    pub narms: c_int,
    pub eligible: *const PgBitmapset,
    pub csss: *mut *mut c_void,
    pub ists: *mut *mut c_void,
    pub has_pair: bool,
    pub pair_a0: c_int,
    pub pair_a1: c_int,
    pub cohort_of: *mut c_int,
    pub cohort_sz: *mut c_int,
    pub eb: *mut SiftErrBuf,
}
pub unsafe fn two_partition_cohorts_inner(
    TwoPartitionCohortsInnerArgs {
        order,
        nord,
        narms,
        eligible,
        csss,
        ists,
        has_pair,
        pair_a0,
        pair_a1,
        cohort_of,
        cohort_sz,
        eb,
    }: TwoPartitionCohortsInnerArgs,
) -> Result<c_int, SiftStatus> {
    unsafe {
        let mut elig = vec![false; narms.max(1) as usize];
        for &a in { sift_pg_base::guard::opt_slice(order, nord.max(0) as usize) } {
            if !{ pg_bms_is_member(a, eligible) } {
                continue;
            }
            let mut eligible_value = false;
            super::abi::check(pg::sift_two_pg_single(
                &mut eligible_value,
                (*csss.add(a as usize)).cast(),
                (*ists.add(a as usize)).cast(),
            ))?;
            if eligible_value {
                elig[a as usize] = true;
            }
        }
        let mut ctx = ArmsCompatCtx {
            ists: ists.cast_const(),
            eb,
        };
        Ok({
            sift_rs_two_partition_arm_cohorts(SiftRsTwoPartitionArmCohortsArgs {
                order: opt_slice(order, nord.max(0) as usize),
                nord,
                narms,
                eligible: opt_slice(elig.as_ptr(), narms.max(0) as usize),
                has_pair,
                pair_a0,
                pair_a1,
                cohort_of: opt_slice_mut(cohort_of, narms.max(0) as usize),
                cohort_sz: opt_slice_mut(cohort_sz, narms.max(0) as usize),
                cb_ctx: (&raw mut ctx).cast(),
                compat_fn: arms_compat_cb,
            })
        })
    }
}
#[derive(Debug)]
pub struct SiftTwoPartitionCohortsArgs {
    pub order: *const c_int,
    pub nord: c_int,
    pub narms: c_int,
    pub eligible: *const PgBitmapset,
    pub csss: *mut *mut sift_abi::PgCustomScanState,
    pub ists: *mut *mut c_void,
    pub has_pair: bool,
    pub pair_a0: c_int,
    pub pair_a1: c_int,
    pub cohort_of: *mut c_int,
    pub cohort_sz: *mut c_int,
}
pub unsafe fn sift_two_partition_cohorts(
    SiftTwoPartitionCohortsArgs {
        order,
        nord,
        narms,
        eligible,
        csss,
        ists,
        has_pair,
        pair_a0,
        pair_a1,
        cohort_of,
        cohort_sz,
    }: SiftTwoPartitionCohortsArgs,
) -> c_int {
    let mut out = 0;
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            match two_partition_cohorts_inner(TwoPartitionCohortsInnerArgs {
                order,
                nord,
                narms,
                eligible,
                csss: csss.cast(),
                ists,
                has_pair,
                pair_a0,
                pair_a1,
                cohort_of,
                cohort_sz,
                eb,
            }) {
                Ok(n) => {
                    out = n;
                    SiftStatus::Ok
                }
                Err(st) => st,
            }
        });
    }
    out
}
pub unsafe fn two_pair_rollup_ok(
    outer_spec: *const CSiftAggSpec,
    ist0: *const c_void,
    ist1: *const c_void,
    p0: *const c_void,
    p1: *const c_void,
    sub_ecol: c_int,
    eb: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    unsafe {
        if sub_ecol < 0 || !{ arms_scan_compatible(ist0, ist1, eb) } {
            return Ok(false);
        }
        let mut m0 = [0u64; 5];
        let mut m1 = [0u64; 5];
        let mut comparable = false;
        let (mut left_count, mut right_count) = (0, 0);
        let mut rewrite_dist_id = 0;
        let (mut left_leaves, mut right_leaves) = (0, 0);
        super::abi::check(pg::sift_two_pg_rewrite(
            &mut comparable,
            &mut left_count,
            &mut right_count,
            (ist0.cast_mut()).cast(),
            (ist1.cast_mut()).cast(),
            (p0.cast_mut()).cast(),
            (p1.cast_mut()).cast(),
            (m0.as_mut_ptr()).cast(),
            (m1.as_mut_ptr()).cast(),
            &mut rewrite_dist_id,
            &mut left_leaves,
            &mut right_leaves,
        ))?;
        if !comparable {
            return Ok(false);
        }
        let leaves0 = left_leaves as usize as *const c_int;
        let leaves1 = right_leaves as usize as *const c_int;
        let n0 = left_count as c_int;
        let n1 = right_count as c_int;
        let mut map = [0; SIFT_AGG_XELEM_COLS];
        let mut identity = true;
        if !sift_rs_two_pair_elem_check(SiftRsTwoPairElemCheckArgs {
            leaves0: opt_slice(leaves0, n0.max(0) as usize),
            n0,
            leaves1: opt_slice(leaves1, n1.max(0) as usize),
            n1,
            map_out: opt_slice_mut(map.as_mut_ptr(), n0.max(0) as usize),
            identity_out: &mut identity,
            m0: opt_slice(m0.as_ptr(), 5),
            m1: opt_slice(m1.as_ptr(), 5),
            nmasks: 5,
        }) {
            return Ok(false);
        }
        let mut pay0 = [0u32; 16];
        let mut pay1 = [0u32; 16];
        let mut equivalent = false;
        let mut compatible_metadata = (outer_spec.cast_mut()).cast();
        let mut lookup_dims = 0;
        let mut filter_union = 0;
        let mut key_flags = 0;
        let mut aggregate_counts = 0;
        super::abi::check(pg::sift_two_pg_compatible(
            identity,
            &mut equivalent,
            i64::from(n0),
            i64::from(sub_ecol),
            &mut compatible_metadata,
            (ist0.cast_mut()).cast(),
            (ist1.cast_mut()).cast(),
            (p0.cast_mut()).cast(),
            (p1.cast_mut()).cast(),
            (map.as_mut_ptr()).cast(),
            pay0.as_mut_ptr() as usize as u64,
            pay1.as_mut_ptr() as usize as u64,
            &mut lookup_dims,
            &mut filter_union,
            &mut key_flags,
            &mut aggregate_counts,
            eb,
        ))?;
        if !equivalent {
            return Ok(false);
        }
        let metadata = compatible_metadata;
        let meta_i = metadata.cast::<c_int>();
        let ok_meta = {
            let p0_mrl = *meta_i;
            let p1_mrl = *meta_i.add(1);
            let p0_dld = *meta_i.add(2);
            let p1_dld = *meta_i.add(3);
            let p0_med = *meta_i.add(4);
            let p1_med = *meta_i.add(5);
            let p0_nsk = *meta_i.add(6);
            let p1_nsk = *meta_i.add(7);
            let p0_mdr = *meta_i.add(8);
            let p1_mdr = *meta_i.add(9);
            let p0_mip = *meta_i.add(10);
            let p1_mip = *meta_i.add(11);
            let n_lpay = *meta_i.add(12);
            sift_rs_two_pair_rollup_meta_ok(SiftRsTwoPairRollupMetaOkArgs {
                sub_ecol,
                p0_mapped_raw_leaf: p0_mrl,
                p1_mapped_raw_leaf: p1_mrl,
                p0_dead_left_dim: p0_dld,
                p1_dead_left_dim: p1_dld,
                p0_mapping_entity_dim: p0_med,
                p1_mapping_entity_dim: p1_med,
                p0_lookup_dims: (lookup_dims & 0xffff_ffff) as u32,
                p1_lookup_dims: (lookup_dims >> 32) as u32,
                g0: &pay0[..n_lpay.max(0) as usize],
                g1: &pay1[..n_lpay.max(0) as usize],
                p0_elem_filter_union: filter_union,
                p0_n_spine_keys: p0_nsk,
                p1_n_spine_keys: p1_nsk,
                p0_has_month: (key_flags & 1) != 0,
                p1_has_month: (key_flags & 2) != 0,
                p0_month_shifted: (key_flags & 4) != 0,
                p1_month_shifted: (key_flags & 8) != 0,
                p0_month_unit: (aggregate_counts & 0xffff_ffff) as u32,
                p1_month_unit: (aggregate_counts >> 32) as u32,
                p0_month_date_rcol: p0_mdr,
                p1_month_date_rcol: p1_mdr,
                p0_month_iv_pay: p0_mip,
                p1_month_iv_pay: p1_mip,
            })
        };
        if !ok_meta {
            return Ok(false);
        }
        let mut m = rewrite_dist_id;
        while m != 0 {
            let j = m.trailing_zeros() as c_int;
            m &= m - 1;
            let (mut left_distinct, mut right_distinct) = (false, false);
            let mut same_bin = false;
            let (mut left_index, mut right_index) = (0, 0);
            let (mut left_type, mut right_type) = (0, 0);
            super::abi::check(pg::sift_two_pg_aggregate(
                &mut left_distinct,
                &mut right_distinct,
                &mut same_bin,
                i64::from(j),
                &mut left_index,
                &mut right_index,
                (p0.cast_mut()).cast(),
                (p1.cast_mut()).cast(),
                &mut left_type,
                &mut right_type,
            ))?;
            if !sift_rs_two_pair_rollup_agg_ok(SiftRsTwoPairRollupAggOkArgs {
                a0_src: left_type as u32,
                a1_src: right_type as u32,
                a0_has_bin: left_distinct,
                a1_has_bin: right_distinct,
                a0_ecol: left_index as c_int,
                a1_ecol: right_index as c_int,
                bin_eq: same_bin,
                elem_map: &map[..n0.max(0) as usize],
            }) {
                return Ok(false);
            }
        }
        Ok(true)
    }
}
