use crate::abi::pg_leaves::void_ptr;
use crate::abi::pg_leaves::{list_len, list_nth_ptr};
use crate::abi::spec::{CSiftAggExplainStats, CSiftAggSpec};
use crate::group::summary::{
    sift_agg_group_budget, sift_agg_group_bytes, sift_agg_group_spill_parts, sift_agg_group_spill_stats,
};
use crate::host::{explain_int, explain_text};
use crate::shared::externs as pg;
use crate::two::abi::{
    CTwoStateTail, SIFT_AGG_XELEM_COLS, TWO_DIM_ANTI, TWO_DIM_INNER, TWO_DIM_LEFT, TWO_DIM_SEMI, TWO_DIM_SPINE_LEFT,
    pg_bms_is_member, pg_exec_proc_node, pg_hash_next, pg_hash_probe_each, state_tail,
};
use crate::two::fold::{TwoFold, sift_two_fold_cells};
use crate::two::hash::{
    CTwoHash, sift_two_hash_close, sift_two_hash_left, sift_two_hash_nrows, sift_two_hash_spilled,
    sift_two_hash_unmatched,
};
use crate::two::join::{sift_rs_two_fmt_io_mem, sift_rs_two_pair_elem_check};
use crate::two::plan_bridges::{
    sift_rs_two_accum_arm_stats, sift_rs_two_add_group_stats, sift_rs_two_explain_has_stats,
    sift_rs_two_star_dims_compat, sift_two_xdim_keys_match,
};
use crate::two::plan_exports::{sift_rs_two_pair_rollup_agg_ok, sift_rs_two_pair_rollup_meta_ok};
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::PgList;
use sift_abi::{PgBitmapset, PgExecutorState, PgExplainState};
use sift_host::SiftError;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_pg_base::pg::explain::Explain;
pub fn two_fold_pair(
    st_ptr: super::abi::TwoState<'_>,
    fold: &mut TwoFold,
    cell: Option<&sift_abi::HostSlot>,
    sp: Option<&sift_abi::HostSlot>,
) -> Result<(), SiftError> {
    let cell_p = cell.map_or(ptr::null_mut(), |p| ptr::from_ref(p).cast_mut());
    let sp_p = sp.map_or(ptr::null_mut(), |p| ptr::from_ref(p).cast_mut());
    unsafe {
        let st = state_tail(st_ptr);
        if !st.post.is_null() {
            let mut qualifies = false;
            crate::guard::call_host(|eb| {
                pg::sift_two_pg_qual(&mut qualifies, st.post.cast(), st.post_cx.cast(), cell_p.cast(), sp_p.cast(), eb)
            })?;
            if !qualifies {
                return Ok(());
            }
        }
        super::fold::sift_rs_two_fold_cell(fold, cell, sp)
    }
}
struct TwoSpillEmit<'a> {
    st: super::abi::TwoState<'a>,
    fold: &'a mut TwoFold,
    err: Option<SiftError>,
}
unsafe extern "C" fn fold_spilled_pair(arg: *mut c_void, cell: *mut sift_abi::HostSlot, sp: *mut sift_abi::HostSlot) {
    unsafe {
        let se = &mut *arg.cast::<TwoSpillEmit<'_>>();
        if se.err.is_some() {
            return;
        }
        if let Err(e) = two_fold_pair(se.st, se.fold, cell.as_ref(), sp.as_ref()) {
            se.err = Some(e);
        }
    }
}
pub fn two_fold_unmatched(
    st_ptr: super::abi::TwoState<'_>,
    fold: &mut TwoFold,
    hash: &mut CTwoHash,
) -> Result<(), SiftError> {
    unsafe {
        let st = state_tail(st_ptr);
        let arm0 = list_nth_ptr(st.arms.cast::<PgList>().as_ref(), 0);
        let null_slot = super::abi::output(|slot, eb| pg::sift_two_pg_null_slot(arm0.cast(), slot, eb))?;
        let none = null_slot;
        let mut res = Ok(());
        loop {
            let sp = sift_two_hash_unmatched(hash);
            if sp.is_null() {
                break;
            }
            if let Err(s) = two_fold_pair(st_ptr, fold, none.cast::<sift_abi::HostSlot>().as_ref(), sp.as_ref()) {
                res = Err(s);
                break;
            }
        }
        let _ = super::ops::drop_slot(&mut *none.cast()).map_err(|e| crate::guard::write_error(ptr::null_mut(), &e));
        res
    }
}
pub fn two_fold_hashed(
    st_ptr: super::abi::TwoState<'_>,
    fold: &mut TwoFold,
    hash: &mut CTwoHash,
) -> Result<(), SiftError> {
    unsafe {
        let st = state_tail(st_ptr);
        let narms = list_len(st.arms.cast::<PgList>().as_ref());
        if sift_two_hash_spilled(hash) {
            let arm0 = if narms > 0 { list_nth_ptr(st.arms.cast::<PgList>().as_ref(), 0) } else { ptr::null_mut() };
            for arm in crate::abi::pg_leaves::list_iter_ptr::<u8>(st.arms.cast()) {
                while let Some(cell) = pg_exec_proc_node(&mut *arm.cast())? {
                    crate::guard::call_host(|eb| {
                        crate::common::status(
                            crate::two::hash::sift_r3_th_put_cell_pg(&mut *hash, &*cell.cast()),
                            &mut *eb,
                        )
                    })?;
                }
            }
            let mut se = TwoSpillEmit { st: st_ptr, fold, err: None };
            crate::guard::call_host(|eb| {
                pg::sift_two_pg_spill(
                    ptr::from_mut(hash).cast(),
                    arm0.cast(),
                    void_ptr(fold_spilled_pair as *const ()),
                    (&raw mut se).cast(),
                    eb,
                )
            })?;
            return match se.err {
                None => Ok(()),
                Some(e) => Err(e),
            };
        }
        if !sift_two_hash_spilled(hash) && sift_two_hash_nrows(hash) == 0 && !sift_two_hash_left(hash) {
            return Ok(());
        }
        for arm in crate::abi::pg_leaves::list_iter_ptr::<u8>(st.arms.cast()) {
            while let Some(cell) = pg_exec_proc_node(&mut *arm.cast())? {
                pg_hash_probe_each(hash, &*cell.cast(), |sp| {
                    two_fold_pair(
                        st_ptr,
                        fold,
                        cell.cast::<sift_abi::HostSlot>().as_ref(),
                        sp.cast::<sift_abi::HostSlot>().as_ref(),
                    )
                })?;
            }
        }
        if sift_two_hash_left(hash) {
            two_fold_unmatched(st_ptr, fold, hash)?;
        }
        Ok(())
    }
}
fn store_dim(st: &CTwoStateTail, d: c_int, sp: Option<&sift_abi::HostSlot>) -> Result<(), SiftError> {
    unsafe {
        super::ops_exec::store_dimension(
            &*st.dim_slot.cast(),
            sp,
            *st.dim_off.add(d as usize) as usize,
            *st.dim_ncols.add(d as usize) as usize,
        )
    }
}
fn probe_dims(
    st_ptr: super::abi::TwoState<'_>,
    fold: &mut TwoFold,
    hashes: &mut [&mut CTwoHash],
    cell: Option<&sift_abi::HostSlot>,
    d: c_int,
) -> Result<(), SiftError> {
    let cell_p = cell.map_or(ptr::null_mut(), |p| ptr::from_ref(p).cast_mut());
    unsafe {
        let st = state_tail(st_ptr);
        let Some((hash, rest)) = hashes.split_first_mut() else {
            return two_fold_pair(st_ptr, fold, cell, st.dim_slot.cast::<sift_abi::HostSlot>().as_ref());
        };
        let kind = *st.dim_kind.add(d as usize);
        crate::guard::call_host(|eb| {
            pg::sift_two_pg_probe(
                st.hash_cx.cast(),
                st.dim_slot.cast(),
                ptr::from_mut(&mut **hash).cast(),
                cell_p.cast(),
                eb,
            )
        })?;
        let mut next_sp = || -> Result<*mut sift_abi::HostSlot, SiftError> { pg_hash_next(hash) };
        if kind == TWO_DIM_SEMI {
            let sp = next_sp()?;
            if !sp.is_null() {
                store_dim(st, d, sp.as_ref())?;
                probe_dims(st_ptr, fold, rest, cell, d + 1)?;
            }
            return Ok(());
        }
        if kind == TWO_DIM_ANTI {
            if next_sp()?.is_null() {
                store_dim(st, d, None)?;
                probe_dims(st_ptr, fold, rest, cell, d + 1)?;
            }
            return Ok(());
        }
        let mut matched = false;
        loop {
            let sp = next_sp()?;
            if sp.is_null() {
                break;
            }
            matched = true;
            store_dim(st, d, sp.as_ref())?;
            probe_dims(st_ptr, fold, rest, cell, d + 1)?;
        }
        if !matched && kind == TWO_DIM_LEFT {
            store_dim(st, d, None)?;
            probe_dims(st_ptr, fold, rest, cell, d + 1)?;
        }
        Ok(())
    }
}
pub fn two_fold_arms(st_ptr: super::abi::TwoState<'_>, fold: &mut TwoFold) -> Result<(), SiftError> {
    unsafe {
        let st = state_tail(st_ptr);
        if st.ndims == 0 {
            for arm in crate::abi::pg_leaves::list_iter_ptr::<u8>(st.arms.cast()) {
                while let Some(cell) = pg_exec_proc_node(&mut *arm.cast())? {
                    two_fold_pair(st_ptr, fold, cell.cast::<sift_abi::HostSlot>().as_ref(), None)?;
                }
            }
            return Ok(());
        }
        let (custom_ps, scan_desc) = super::abi::scan_slots(st_ptr);
        let dk0 = *st.dim_kind;
        if st.ndims == 1 && (dk0 == TWO_DIM_INNER || dk0 == TWO_DIM_SPINE_LEFT) {
            let hash = super::hash::two_hash_new(
                list_nth_ptr(st.dims.cast::<PgList>().as_ref(), 0).cast::<PgList>().as_mut(),
                &mut *list_nth_ptr(custom_ps.cast::<PgList>().as_ref(), 0).cast(),
                &*st.hash_cx,
                &mut *st.gcx,
                true,
            )?;
            let res = two_fold_hashed(st_ptr, fold, &mut *hash);
            sift_two_hash_close(&mut *hash);
            return res;
        }
        let nd = st.ndims as usize;
        let mut hashes = Vec::with_capacity(nd);
        let mut none: *mut c_void = ptr::null_mut();
        let res = (|| -> Result<(), SiftError> {
            for (dm, cp) in (crate::abi::pg_leaves::list_iter_ptr::<u8>(st.dims.cast())
                .zip(crate::abi::pg_leaves::list_iter_ptr::<u8>(custom_ps.cast())))
            .take(nd)
            {
                hashes.push(&mut *super::hash::two_hash_new(
                    dm.cast::<PgList>().as_mut(),
                    &mut *cp.cast(),
                    &*st.hash_cx,
                    &mut *st.gcx,
                    false,
                )?);
            }
            if hashes.len() != nd {
                return Err(SiftError::invariant("missing dimension hash table"));
            }
            // Empty INNER or SEMI dimension short-circuits before executing arms (matches PG HashJoin).
            for (d, h) in hashes.iter().enumerate() {
                let kind = *st.dim_kind.add(d);
                if (kind == TWO_DIM_INNER || kind == TWO_DIM_SEMI)
                    && !sift_two_hash_spilled(h)
                    && sift_two_hash_nrows(h) == 0
                {
                    return Ok(());
                }
            }
            for (i, arm) in crate::abi::pg_leaves::list_iter_ptr::<u8>(st.arms.cast()).enumerate() {
                let i = i as i32;
                let disj = pg_bms_is_member(i, st.disjoint_arms.as_ref());
                let afold = if disj {
                    let new_fold = super::direct::new_fold(
                        &*st.spec,
                        st.inputs.as_mut(),
                        st.fold_cx.as_mut(),
                        &mut *st.gcx,
                        scan_desc.cast::<sift_abi::PgTupleDesc>().as_mut(),
                    )?;
                    &mut *new_fold
                } else {
                    &mut *fold
                };

                super::ops::clear_slot(&mut *st.dim_slot.cast())?;
                while let Some(probe_slot) = pg_exec_proc_node(&mut *arm.cast())? {
                    probe_dims(st_ptr, afold, &mut hashes, probe_slot.cast::<sift_abi::HostSlot>().as_ref(), 0)?;
                }
                if disj {
                    super::fold::sift_rs_two_fold_finish(afold)?;
                    let folded_group = (afold).group;
                    let idx = st.n_arm_groups as usize;
                    *st.arm_groups.add(idx) = folded_group;
                    st.n_arm_groups += 1;
                    st.cells += sift_two_fold_cells(afold);
                    st.disjoint_folds += 1;
                }
            }
            if sift_two_hash_left(hashes[0]) {
                let arm0 = list_nth_ptr(st.arms.cast::<PgList>().as_ref(), 0);
                let null_slot = super::abi::output(|slot, eb| pg::sift_two_pg_null_slot(arm0.cast(), slot, eb))?;
                none = null_slot.cast();

                super::ops::clear_slot(&mut *st.dim_slot.cast())?;
                loop {
                    let sp = sift_two_hash_unmatched(hashes[0]);
                    if sp.is_null() {
                        break;
                    }
                    store_dim(st, 0, sp.as_ref())?;
                    probe_dims(st_ptr, fold, &mut hashes[1..], none.cast::<sift_abi::HostSlot>().as_ref(), 1)?;
                }
            }
            Ok(())
        })();
        if !none.is_null() {
            let _ =
                super::ops::drop_slot(&mut *none.cast()).map_err(|e| crate::guard::write_error(ptr::null_mut(), &e));
        }
        for h in hashes {
            sift_two_hash_close(h);
        }
        res
    }
}
fn two_add_group_stats(g: Option<&crate::group::abi::CSiftAggGroup>, ex: &mut CSiftAggExplainStats, sum_peak: bool) {
    let Some(g_r) = g else {
        return;
    };
    let (mut puts, mut bytes) = (0u64, 0u64);
    unsafe {
        sift_agg_group_spill_stats(g_r, &mut puts, &mut bytes);
        let parts = sift_agg_group_spill_parts(g_r);
        let peak = sift_agg_group_bytes(g_r);
        let budget = sift_agg_group_budget(g_r);
        sift_rs_two_add_group_stats(ex, puts, bytes, parts, peak, budget, sum_peak);
    }
}
pub fn two_explain_routes(
    st_ptr: super::abi::TwoState<'_>,
    es: &mut PgExplainState,
    analyze: bool,
) -> Result<(), SiftError> {
    unsafe {
        let st = state_tail(st_ptr);
        let narms = list_len(st.arms.cast::<PgList>().as_ref());
        let mut routes = Vec::with_capacity(narms as usize);
        let mut keys = Vec::with_capacity(narms as usize);
        for arm in crate::abi::pg_leaves::list_iter_ptr::<u8>(st.arms.cast()) {
            let Some(state) = super::explain::arm_state(arm.cast::<sift_pg_base::sys::pg::PlanState>().as_ref())?
            else {
                continue;
            };
            let Some(spec) = state.spec.as_ref() else {
                continue;
            };
            let Some(route) = spec.route.cast::<crate::shared::plan::scope_route_cache::CSiftAggScopeRoute>().as_ref()
            else {
                continue;
            };
            if route.keys.is_null() && (!analyze || route.router.is_null()) {
                continue;
            }
            routes.push((route, spec.relid));
            keys.push(sift_agg_two::cohort::ExplainRouteKey {
                eff_oid: if route.summary_oid == 0 { spec.relid } else { route.summary_oid },
                ord: route.ord as u32,
                once: route.once,
                has_router: !route.router.is_null(),
                kept: route.kept as u64,
                total: route.total as u64,
            });
        }
        let sel = sift_agg_two::cohort::dedup_explain_routes(&keys, analyze, 16);
        if let Some(&first) = sel.first() {
            let emit_one = |idx: usize| {
                let (route, relid) = routes[idx];
                crate::host::sift_agg_scope_route_explain(route, relid, es)
            };
            emit_one(first)?;
            if sel.len() > 1 {
                es.open_group(c"Scope Routes", Some(c"Scope Routes"), false)?;
                for sidx in sel {
                    es.open_group(c"Route", None, true)?;
                    emit_one(sidx)?;
                    es.close_group(c"Route", None, true)?;
                }
                es.close_group(c"Scope Routes", Some(c"Scope Routes"), false)?;
            }
        }
        Ok(())
    }
}
pub fn two_explain_arms(
    st_ptr: super::abi::TwoState<'_>,
    es: &mut PgExplainState,
    text_fmt: bool,
    verbose: bool,
) -> Result<(), SiftError> {
    let es_p = ptr::from_mut(es);
    unsafe {
        let st = state_tail(st_ptr);
        let mut ex: CSiftAggExplainStats = sift_pg_base::zero::FromZeros::new_zeroed();
        let mut star_passes = 0u32;
        two_add_group_stats(st.group.cast::<crate::group::abi::CSiftAggGroup>().as_ref(), &mut ex, true);
        for i in 0..st.n_arm_groups.max(0) as usize {
            two_add_group_stats(
                (*st.arm_groups.add(i)).cast::<crate::group::abi::CSiftAggGroup>().as_ref(),
                &mut ex,
                true,
            );
        }
        ex.spill_count += st.inner_spill_count;
        ex.spill_bytes += st.inner_spill_bytes;
        ex.spill_partitions += st.inner_spill_parts;
        ex.peak_mem_bytes = ex.peak_mem_bytes.max(st.inner_peak_bytes);
        ex.budget_mem_bytes = ex.budget_mem_bytes.max(st.inner_budget_bytes);
        for arm in crate::abi::pg_leaves::list_iter_ptr::<u8>(st.arms.cast()) {
            if let Some(state) = super::explain::arm_state(arm.cast::<sift_pg_base::sys::pg::PlanState>().as_ref())? {
                sift_rs_two_accum_arm_stats(&mut ex, &state.stats);
                star_passes = star_passes.max(state.star_passes);
                two_add_group_stats(state.group.cast::<crate::group::abi::CSiftAggGroup>().as_ref(), &mut ex, false);
            }
        }
        if text_fmt {
            if star_passes > 1 {
                crate::guard::call_host(|eb| {
                    explain_int(es_p, c"Lookup Passes".as_ptr(), ptr::null(), i64::from(star_passes), eb)
                })?;
            }
            if ex.spill_count > 0 || verbose {
                let mut buf = [0; 160];

                sift_rs_two_fmt_io_mem(
                    ex.peak_mem_bytes,
                    ex.budget_mem_bytes,
                    ex.spill_count,
                    ex.spill_bytes,
                    ex.spill_partitions,
                    &mut buf,
                );

                crate::guard::call_host(|eb| explain_text(es_p, c"I/O and Memory".as_ptr(), buf.as_ptr(), eb))?;
            }
            return Ok(());
        }
        if sift_rs_two_explain_has_stats(&ex) {
            super::explain::explain_aggregate(es, &ex)?;
        }
        Ok(())
    }
}
fn arms_scan_compatible(a: &sift_abi::handles::SiftAggState, b: &sift_abi::handles::SiftAggState) -> bool {
    let (a, b) = (ptr::from_ref(a).cast_mut(), ptr::from_ref(b).cast_mut());
    unsafe {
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
        sift_pg_base::pg::frame::global::result(|| {
            crate::guard::call_host(|_| {
                pg::sift_two_pg_pair_source(
                    &mut available,
                    &mut same_quals,
                    &mut sources_a,
                    &mut sources_b,
                    &mut keys_a,
                    &mut keys_b,
                    &mut estate_addr,
                    a,
                    b,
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
                )
            })
        });
        if !available {
            return false;
        }
        if !sift_agg_two::exec_plan::arms_scan_meta_compat(
            sources_a as c_int,
            sources_b as c_int,
            (f & 1) != 0,
            (f & 2) != 0,
            (f & 4) != 0,
            (f & 8) != 0,
            (f & 16) != 0,
            (f & 32) != 0,
            (f & 64) != 0,
            (f & 128) != 0,
            (f & 256) != 0,
            (f & 512) != 0,
            (f & 1024) != 0,
            (summaries & 0xffff_ffff) as u32,
            (summaries >> 32) as u32,
            (ordinals & 0xffff_ffff) as u32,
            (ordinals >> 32) as u32,
            (f & 2048) != 0,
            (f & 4096) != 0,
            (f & 8192) != 0,
            (f & 16384) != 0,
            (f & 32768) != 0,
            (f & 65536) != 0,
            (f & 131072) != 0,
            (relation_ids & 0xffff_ffff) as u32,
            (relation_ids >> 32) as u32,
            (index_ids & 0xffff_ffff) as u32,
            (index_ids >> 32) as u32,
            keys_a as c_int,
            keys_b as c_int,
            (dimensions & 0xffff_ffff) as u32,
            (dimensions >> 32) as u32,
        ) {
            return false;
        }
        if (f & 1) != 0 {
            let x = plan_a.cast::<crate::abi::spec::CSiftAggExt>();
            let y = plan_b.cast::<crate::abi::spec::CSiftAggExt>();
            let pa: *mut PgList = paths_a.cast();
            let pb: *mut PgList = paths_b.cast();
            let estate: *mut PgExecutorState = crate::abi::pg_leaves::u64_p(estate_addr as u64);
            let npa = list_len(pa.as_ref());
            let npb = list_len(pb.as_ref());
            if !sift_rs_two_star_dims_compat(x.as_ref(), y.as_ref(), npa, npb, |d, j| {
                if !sift_two_xdim_keys_match(&(*x).dim[d as usize], &(*y).dim[j as usize], true) {
                    return false;
                }
                sift_pg_base::pg::frame::global::result_out(false, |out| {
                    let mut compatible = false;
                    crate::guard::call_host(|eb| {
                        pg::sift_two_pg_same_dim(&mut compatible, i64::from(d), i64::from(j), estate.cast(), pa, pb, eb)
                    })?;
                    *out = compatible;
                    Ok(())
                })
            }) {
                return false;
            }
        }
        same_quals
    }
}
pub(super) fn partition_cohorts(
    order: &[c_int],
    eligible: Option<&PgBitmapset>,
    csss: &[*mut c_void],
    ists: &[*mut c_void],
    has_pair: bool,
    pair_a0: c_int,
    pair_a1: c_int,
    cohort_of: &mut [c_int],
    cohort_sz: &mut [c_int],
) -> Result<usize, SiftError> {
    unsafe {
        let mut elig = vec![false; ists.len()];
        for &a in order {
            if !pg_bms_is_member(a, eligible) {
                continue;
            }
            let mut eligible_value = false;
            crate::guard::call_host(|_| {
                pg::sift_two_pg_single(&mut eligible_value, csss[a as usize].cast(), ists[a as usize].cast())
            })?;
            if eligible_value {
                elig[a as usize] = true;
            }
        }
        Ok(sift_agg_two::cohort::partition_arm_cohorts(
            order,
            ists.len(),
            &elig,
            has_pair,
            pair_a0,
            pair_a1,
            cohort_of,
            cohort_sz,
            |rep, arm| arms_scan_compatible(&*ists[rep as usize].cast(), &*ists[arm as usize].cast()),
        ))
    }
}
pub fn two_pair_rollup_ok(
    outer_spec: &CSiftAggSpec,
    ist0: &sift_abi::handles::SiftAggState,
    ist1: &sift_abi::handles::SiftAggState,
    p0: &sift_abi::handles::SiftTwoExtPlan,
    p1: &sift_abi::handles::SiftTwoExtPlan,
    sub_ecol: c_int,
) -> Result<bool, SiftError> {
    if sub_ecol < 0 || !arms_scan_compatible(ist0, ist1) {
        return Ok(false);
    }
    let (ist0, ist1) = (ptr::from_ref(ist0).cast_mut(), ptr::from_ref(ist1).cast_mut());
    let (p0, p1) = (ptr::from_ref(p0).cast_mut(), ptr::from_ref(p1).cast_mut());
    unsafe {
        let mut m0 = [0u64; 5];
        let mut m1 = [0u64; 5];
        let mut comparable = false;
        let (mut left_count, mut right_count) = (0, 0);
        let mut rewrite_dist_id = 0;
        let (mut left_leaves, mut right_leaves) = (0, 0);
        crate::guard::call_host(|_| {
            pg::sift_two_pg_rewrite(
                &mut comparable,
                &mut left_count,
                &mut right_count,
                ist0,
                ist1,
                p0,
                p1,
                (m0.as_mut_ptr()).cast(),
                (m1.as_mut_ptr()).cast(),
                &mut rewrite_dist_id,
                &mut left_leaves,
                &mut right_leaves,
            )
        })?;
        if !comparable {
            return Ok(false);
        }
        let leaves0 = crate::abi::pg_leaves::u64_p::<c_int>(left_leaves).cast_const();
        let leaves1 = crate::abi::pg_leaves::u64_p::<c_int>(right_leaves).cast_const();
        let n0 = left_count as c_int;
        let n1 = right_count as c_int;
        let mut map = [0; SIFT_AGG_XELEM_COLS];
        let mut identity = true;
        if !sift_rs_two_pair_elem_check(
            opt_slice(leaves0, n0.max(0) as usize),
            n0,
            opt_slice(leaves1, n1.max(0) as usize),
            n1,
            opt_slice_mut(map.as_mut_ptr(), n0.max(0) as usize),
            &mut identity,
            opt_slice(m0.as_ptr(), 5),
            opt_slice(m1.as_ptr(), 5),
            5,
        ) {
            return Ok(false);
        }
        let mut pay0 = [0u32; 16];
        let mut pay1 = [0u32; 16];
        let mut equivalent = false;
        let mut compatible_metadata = void_ptr(outer_spec);
        let mut lookup_dims = 0;
        let mut filter_union = 0;
        let mut key_flags = 0;
        let mut aggregate_counts = 0;
        crate::guard::call_host(|eb| {
            pg::sift_two_pg_compatible(
                identity,
                &mut equivalent,
                i64::from(n0),
                i64::from(sub_ecol),
                &mut compatible_metadata,
                ist0,
                ist1,
                p0,
                p1,
                (map.as_mut_ptr()).cast(),
                pay0.as_mut_ptr() as usize as u64,
                pay1.as_mut_ptr() as usize as u64,
                &mut lookup_dims,
                &mut filter_union,
                &mut key_flags,
                &mut aggregate_counts,
                eb,
            )
        })?;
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
            sift_rs_two_pair_rollup_meta_ok(
                sub_ecol,
                p0_mrl,
                p1_mrl,
                p0_dld,
                p1_dld,
                p0_med,
                p1_med,
                (lookup_dims & 0xffff_ffff) as u32,
                (lookup_dims >> 32) as u32,
                &pay0[..n_lpay.max(0) as usize],
                &pay1[..n_lpay.max(0) as usize],
                filter_union,
                p0_nsk,
                p1_nsk,
                (key_flags & 1) != 0,
                (key_flags & 2) != 0,
                (key_flags & 4) != 0,
                (key_flags & 8) != 0,
                (aggregate_counts & 0xffff_ffff) as u32,
                (aggregate_counts >> 32) as u32,
                p0_mdr,
                p1_mdr,
                p0_mip,
                p1_mip,
            )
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
            crate::guard::call_host(|_| {
                pg::sift_two_pg_aggregate(
                    &mut left_distinct,
                    &mut right_distinct,
                    &mut same_bin,
                    i64::from(j),
                    &mut left_index,
                    &mut right_index,
                    p0,
                    p1,
                    &mut left_type,
                    &mut right_type,
                )
            })?;
            if !sift_rs_two_pair_rollup_agg_ok(
                left_type as u32,
                right_type as u32,
                left_distinct,
                right_distinct,
                left_index as c_int,
                right_index as c_int,
                same_bin,
                &map[..n0.max(0) as usize],
            ) {
                return Ok(false);
            }
        }
        Ok(true)
    }
}
