use crate::abi::pg_leaves::{list_len, list_nth_i32, list_nth_ptr};
use crate::shared::externs as pg;
use crate::two::abi::{
    CTwoStateTail, SIFT_AGG_MAX_KEYS, TWO_DIM_SPINE_LEFT, pg_bms_add_member, pg_bms_del_member, pg_bms_free,
    pg_bms_is_member, pg_bms_next_member, pg_bms_num_members, pg_expr_type_info, pg_lappend, pg_lappend_int,
    pg_list_free, state_tail,
};
use crate::two::disjoint::two_find_per_gran_pair;
use crate::two::exec::{sift_two_drop_fold, two_open_fold_inner};
use crate::two::fold::{TwoFold, sift_two_fold_add_dist_pieces, sift_two_fold_cells, sift_two_fold_group};
use crate::two::hash::{
    CTwoHash, sift_two_hash_close, sift_two_hash_left, sift_two_hash_spilled, sift_two_hash_unique_keys,
};
use crate::two::join_plan::{two_fold_hashed, two_fold_unmatched, two_pair_rollup_ok};
use crate::two::plan_exports::{CTwoArmRunDecision, sift_rs_two_build_arm_order, sift_rs_two_select_arm_mode};
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::{PgBitmapset, PgExecutorState, PgList};
use sift_host::SiftError;
fn preagg_arm_plan(
    st_ptr: super::abi::TwoState<'_>,
    estate: &mut PgExecutorState,
    arm_idx: c_int,
    arm: &sift_pg_base::sys::pg::PlanState,
    id_attno: c_int,
    spine_cell_keys: Option<&PgList>,
    spine_join_keys: Option<&PgList>,
    sub_out: &mut *mut c_void,
    css_out: &mut *mut c_void,
    ist_out: &mut *mut c_void,
    plan_ptr: &mut sift_abi::handles::SiftTwoExtPlan,
) -> Result<bool, SiftError> {
    let estate_p = ptr::from_mut(estate);
    let spine_cell_p = spine_cell_keys.map_or(ptr::null_mut(), |p| ptr::from_ref(p).cast_mut());
    let spine_join_p = spine_join_keys.map_or(ptr::null_mut(), |p| ptr::from_ref(p).cast_mut());
    let plan_p = ptr::from_mut(plan_ptr);
    unsafe {
        if id_attno < 0 {
            return Ok(false);
        }
        let Some((subplan, custom_scan)) =
            super::ops_exec::inspect_arm(sift_pg_base::pg::planner::live(ptr::from_ref(arm))?)?
        else {
            return Ok(false);
        };
        let state = crate::abi::state::agg_state_tail(custom_scan.cast());
        let Some(spec) = state.spec.as_ref() else {
            return Ok(false);
        };
        let Some(ext) = spec.ext.as_ref() else {
            return Ok(false);
        };
        if !sift_agg_two::exec_plan::preagg_arm_state_ok(
            id_attno,
            state.ran,
            state.arm.started,
            !state.fallback.is_null(),
            true,
            true,
            ext.unnest,
            spec.par_strategy,
            spec.text_indexoid != 0,
            spec.rows,
            i64::from(spec.topk),
            state.nsources,
        ) {
            return Ok(false);
        }
        let mut eligible_value = false;

        crate::guard::call_host(|eb| {
            pg::sift_two_pg_bind(
                &mut eligible_value,
                i64::from(arm_idx),
                i64::from(id_attno),
                st_ptr.as_ptr().cast(),
                estate_p.cast(),
                subplan.cast(),
                custom_scan.cast(),
                spine_cell_p.cast(),
                spine_join_p.cast(),
                plan_p as usize as u64,
                eb,
            )
        })?;
        if !eligible_value {
            return Ok(false);
        }
        *sub_out = subplan.cast();
        *css_out = custom_scan.cast();
        *ist_out = custom_scan.cast();
        Ok(true)
    }
}
fn two_spine_unique_for_outer(st: &CTwoStateTail, hash: &mut CTwoHash) -> Result<bool, SiftError> {
    unsafe {
        if sift_two_hash_unique_keys(hash) {
            return Ok(true);
        }
        let spec = &*st.spec;
        let nin = list_len(st.inputs.cast::<PgList>().as_ref());
        let mut exprs: *mut PgList = ptr::null_mut();
        let mut colls = [0u32; SIFT_AGG_MAX_KEYS];
        let mut n = 0usize;
        for k in 0..spec.keys.count() {
            let key = &spec.keys[k as usize];
            if key.derive != 0
                || c_int::from(key.attno) < 1
                || c_int::from(key.attno) > nin
                || !sift_agg_two::exec_plan::key_in_all_sets(k, &spec.sets)
            {
                continue;
            }
            let e = list_nth_ptr(st.inputs.cast::<PgList>().as_ref(), c_int::from(key.attno) - 1);
            let usable = super::ops::spine_expr_ok(&*st.spec, i64::from(k), e.cast::<sift_abi::PgNode>().as_ref())?;
            if !usable {
                continue;
            }
            let (ety, _, _, ecoll) = pg_expr_type_info(e.cast::<sift_abi::PgNode>().as_ref())?;
            if ety != key.typid {
                continue;
            }
            if n >= SIFT_AGG_MAX_KEYS {
                break;
            }
            exprs = pg_lappend(exprs.as_mut(), e)?;
            colls[n] = if key.collid != 0 { key.collid } else { ecoll };
            n += 1;
        }
        let res = super::ops_exec::unique_keys(hash, exprs.as_ref(), &mut colls);

        pg_list_free(exprs.as_mut());
        res
    }
}
pub fn two_run_preagg<'a>(
    st_ptr: super::abi::TwoState<'a>,
    estate: &mut PgExecutorState,
) -> Result<Option<&'a mut TwoFold>, SiftError> {
    let estate = ptr::from_mut(estate);
    unsafe {
        let st = state_tail(st_ptr);
        let narms = list_len(st.arms.cast::<PgList>().as_ref());
        if narms < 1 {
            return Ok(None);
        }
        let multi = narms > 1;
        let mut spine_cell_keys: *mut c_void = ptr::null_mut();
        let mut spine_join_keys: *mut c_void = ptr::null_mut();
        let dm0 = if st.ndims == 1 { list_nth_ptr(st.dims.cast::<PgList>().as_ref(), 0) } else { ptr::null_mut() };
        let has_mq = if !dm0.is_null() {
            let ops = list_nth_ptr(dm0.cast::<PgList>().as_ref(), 3);
            !list_nth_ptr(ops.cast::<PgList>().as_ref(), 3).is_null()
        } else {
            false
        };
        let dk0 = if st.ndims > 0 { *st.dim_kind } else { 0 };
        if !sift_agg_two::exec_plan::preagg_dims_supported(st.ndims, dk0, !st.post.is_null(), has_mq) {
            return Ok(None);
        }
        if !dm0.is_null() {
            spine_cell_keys = list_nth_ptr(dm0.cast::<PgList>().as_ref(), 1).cast();
            spine_join_keys = list_nth_ptr(dm0.cast::<PgList>().as_ref(), 2).cast();
        }
        let mut non_disjoint: *mut PgBitmapset = ptr::null_mut();
        for a in 0..narms {
            if !{ pg_bms_is_member(a, st.disjoint_arms.as_ref()) } {
                non_disjoint = pg_bms_add_member(non_disjoint.as_mut(), a)?;
            }
        }
        let candidate_pair = pg_bms_num_members(non_disjoint.as_ref()) == 2;
        let mut subs = vec![ptr::null_mut(); narms as usize];
        let mut csss = vec![ptr::null_mut(); narms as usize];
        let mut ists = vec![ptr::null_mut(); narms as usize];
        let mut plan_size = 0; // sizeof(SiftTwoExtPlan)
        crate::guard::call_host(|_| pg::sift_two_pg_size(&mut plan_size))?;
        let plan_sz = plan_size as usize;
        let plans_raw = match crate::common::pg_alloc_bytes(st.gcx, (narms as usize) * plan_sz, 0, true) {
            Ok(p) => p,
            Err(e) => {
                pg_bms_free(non_disjoint.as_mut());
                return Err(e);
            }
        };
        let plan_at = |a: c_int| -> *mut c_void { plans_raw.byte_add((a as usize) * plan_sz).cast() };
        let arm_id_attnos = st.arm_id_attnos;
        let st_arms = st.arms;
        let len = list_len(arm_id_attnos.cast::<PgList>().as_ref());
        let arm_id_of = |a: c_int| {
            if (0..len).contains(&a) { list_nth_i32(arm_id_attnos.cast::<PgList>().as_ref(), a) } else { 0 }
        };
        let (disjoint, id, spec, inputs, dims, ndims, kinds, gcx, hash_cx) =
            (st.disjoint_arms, st.id_attno, st.spec, st.inputs, st.dims, st.ndims, st.dim_kind, st.gcx, st.hash_cx);
        let mut eligible: *mut PgBitmapset = ptr::null_mut();
        for (a_u, arm) in sift_pg_base::pg::ast::list_iter_ptr::<u8>(st_arms.cast()).take(narms as usize).enumerate() {
            let a = a_u as c_int;
            let arm_disjoint = !multi || pg_bms_is_member(a, disjoint.as_ref());
            let raw_id = if !multi { id } else { arm_id_of(a) };
            let id_att = if arm_disjoint || candidate_pair { raw_id } else { 0 };
            if preagg_arm_plan(
                st_ptr,
                &mut *estate,
                a,
                &*arm.cast(),
                id_att,
                spine_cell_keys.cast::<PgList>().as_ref(),
                spine_join_keys.cast::<PgList>().as_ref(),
                &mut subs[a as usize],
                &mut csss[a as usize],
                &mut ists[a as usize],
                &mut *plan_at(a).cast(),
            )? {
                eligible = pg_bms_add_member(eligible.as_mut(), a)?;
            }
        }
        let mut has_pair = false;
        let mut pair_a0 = -1;
        let mut pair_a1 = -1;
        let mut pair_sub_ecol = -1;
        let replan_no_dist = |a: c_int,
                              subs: &mut [*mut c_void],
                              csss: &mut [*mut c_void],
                              ists: &mut [*mut c_void]|
         -> Result<bool, SiftError> {
            let arm = list_nth_ptr(st_arms.cast::<PgList>().as_ref(), a);
            if !{
                preagg_arm_plan(
                    st_ptr,
                    &mut *estate,
                    a,
                    &*arm.cast(),
                    0,
                    spine_cell_keys.cast::<PgList>().as_ref(),
                    spine_join_keys.cast::<PgList>().as_ref(),
                    &mut subs[a as usize],
                    &mut csss[a as usize],
                    &mut ists[a as usize],
                    &mut *plan_at(a).cast(),
                )
            }? {
                return Ok(false);
            }
            let mut dist_id_rewrite_id = 0;

            crate::guard::call_host(|_| pg::sift_two_pg_dist_id((plan_at(a)).cast(), &mut dist_id_rewrite_id))?;
            let rewrite_id = dist_id_rewrite_id;
            Ok(rewrite_id == 0)
        };
        if multi && pg_bms_num_members(non_disjoint.as_ref()) > 0 {
            has_pair = two_find_per_gran_pair(
                &*spec,
                inputs.as_ref(),
                dims.as_ref(),
                sift_pg_base::guard::opt_slice(kinds, ndims.max(0) as usize),
                non_disjoint.as_ref(),
                eligible.as_ref(),
                &*plans_raw.cast(),
                &mut pair_a0,
                &mut pair_a1,
                &mut pair_sub_ecol,
            )?;
            if !has_pair {
                let mut a = -1;
                loop {
                    a = pg_bms_next_member(non_disjoint.as_ref(), a);
                    if a < 0 {
                        break;
                    }
                    if !{ pg_bms_is_member(a, eligible.as_ref()) } {
                        continue;
                    }
                    let mut dist_id_rewrite_id = 0;

                    crate::guard::call_host(|_| pg::sift_two_pg_dist_id((plan_at(a)).cast(), &mut dist_id_rewrite_id))?;
                    let rewrite_id = dist_id_rewrite_id;
                    if rewrite_id == 0 {
                        continue;
                    }
                    if !replan_no_dist(a, &mut subs, &mut csss, &mut ists)? {
                        eligible = pg_bms_del_member(eligible.as_mut(), a)?;
                    }
                }
            }
        }

        pg_bms_free(non_disjoint.as_mut());
        if pg_bms_num_members(eligible.as_ref()) == 0 {
            return Ok(None);
        }
        let mut order = vec![0; narms as usize];
        let nord = sift_rs_two_build_arm_order(narms, has_pair, pair_a0, pair_a1, &mut order);
        let mut fold: *mut TwoFold = ptr::null_mut();
        let mut hash: *mut CTwoHash = ptr::null_mut();
        let mut active_grp: *mut c_void = ptr::null_mut();
        let mut opened_arm: c_int = -1;
        let mut rem_arms: *mut c_void = ptr::null_mut();
        let mut rem_ids: *mut PgList = ptr::null_mut();
        let mut bailed = false;
        let (custom_ps, scan_desc) = super::abi::scan_slots(st_ptr);
        let run_res = (|| -> Result<(), SiftError> {
            if ndims == 1 {
                hash = super::hash::two_hash_new(
                    dm0.cast::<PgList>().as_mut(),
                    &mut *list_nth_ptr(custom_ps.cast::<PgList>().as_ref(), 0).cast(),
                    &*hash_cx,
                    &mut *gcx,
                    true,
                )?;
                if sift_two_hash_spilled(&*hash) {
                    eligible = ptr::null_mut();
                    has_pair = false;
                } else {
                    let unique_spine = two_spine_unique_for_outer(state_tail(st_ptr), &mut *hash)?;
                    if !unique_spine {
                        for a in 0..narms {
                            if pg_bms_is_member(a, eligible.as_ref()) {
                                let mut dist_id_rewrite_id = 0;

                                crate::guard::call_host(|_| {
                                    pg::sift_two_pg_dist_id((plan_at(a)).cast(), &mut dist_id_rewrite_id)
                                })?;
                                let rewrite_id = dist_id_rewrite_id;
                                if rewrite_id != 0 && !replan_no_dist(a, &mut subs, &mut csss, &mut ists)? {
                                    eligible = pg_bms_del_member(eligible.as_mut(), a)?;
                                }
                            }
                        }
                    }
                    if has_pair
                        && (!{ pg_bms_is_member(pair_a0, eligible.as_ref()) }
                            || !{ pg_bms_is_member(pair_a1, eligible.as_ref()) })
                    {
                        eligible = pg_bms_del_member(pg_bms_del_member(eligible.as_mut(), pair_a0)?.as_mut(), pair_a1)?;
                        has_pair = false;
                    }
                }
                if pg_bms_num_members(eligible.as_ref()) == 0 {
                    fold = two_open_fold_inner(st_ptr)?;
                    two_fold_hashed(st_ptr, &mut *fold, &mut *hash)?;
                }
            }
            if pg_bms_num_members(eligible.as_ref()) > 0 {
                let mut shared_done: *mut PgBitmapset = ptr::null_mut();
                let mut shared_bailed: *mut PgBitmapset = ptr::null_mut();
                let mut data_bailed = false;
                if has_pair {
                    let rok = two_pair_rollup_ok(
                        &*spec,
                        &*ists[pair_a0 as usize].cast(),
                        &*ists[pair_a1 as usize].cast(),
                        &*plan_at(pair_a0).cast(),
                        &*plan_at(pair_a1).cast(),
                        pair_sub_ecol,
                    )?;

                    crate::guard::call_host(|_| {
                        pg::sift_two_pg_disjoint(
                            rok,
                            i64::from(pair_sub_ecol),
                            (ists[pair_a0 as usize]).cast(),
                            (plan_at(pair_a0)).cast(),
                            (plan_at(pair_a1)).cast(),
                            gcx.cast(),
                        )
                    })?;
                }
                if !multi || pg_bms_num_members(eligible.as_ref()) >= 2 {
                    let ctx = super::cohorts::CohortCtx {
                        st: st_ptr,
                        estate,
                        subs: &subs,
                        csss: &csss,
                        ists: &ists,
                        plans: plans_raw.cast(),
                        has_pair,
                        pair_a0,
                        pair_a1,
                        hash: hash.cast(),
                    };
                    let mut current = fold.cast();
                    super::cohorts::run_cohorts(
                        &ctx,
                        &order[..nord as usize],
                        narms,
                        eligible.as_ref(),
                        &mut current,
                        &mut shared_done,
                        &mut shared_bailed,
                    )?;
                    fold = current.cast();
                    if !multi {
                        pg_bms_free(shared_bailed.as_mut());
                        shared_bailed = ptr::null_mut();
                    }
                }
                for oi in 0..nord as usize {
                    let a = order[oi];
                    if pg_bms_is_member(a, shared_done.as_ref()) {
                        continue;
                    }
                    let mut run_preagg =
                        pg_bms_is_member(a, eligible.as_ref()) && !{ pg_bms_is_member(a, shared_bailed.as_ref()) };
                    let mut dec = CTwoArmRunDecision::default();

                    sift_rs_two_select_arm_mode(
                        multi,
                        pg_bms_is_member(a, disjoint.as_ref()),
                        has_pair,
                        pair_a0,
                        pair_a1,
                        a,
                        !fold.is_null(),
                        !hash.is_null(),
                        run_preagg,
                        &mut dec,
                    );

                    if run_preagg && dec.defer && data_bailed && !rem_arms.is_null() {
                        let arm = list_nth_ptr(st_arms.cast::<PgList>().as_ref(), a);
                        let can_add = super::ops_exec::stream_can_add(
                            rem_arms.cast::<PgList>().as_mut(),
                            rem_ids.as_mut(),
                            arm.cast::<sift_pg_base::sys::pg::PlanState>().as_ref(),
                            gcx.as_mut(),
                            i64::from(arm_id_of(a)),
                        )?;
                        if can_add {
                            run_preagg = false;
                        }
                    }
                    let mut should_run = false;

                    crate::guard::call_host(|eb| {
                        pg::sift_two_pg_bail(
                            run_preagg,
                            &mut should_run,
                            i64::from(a),
                            st_ptr.as_ptr().cast(),
                            (ists[a as usize]).cast(),
                            (plan_at(a)).cast(),
                            (&raw mut data_bailed).cast(),
                            hash.cast(),
                            eb,
                        )
                    })?;
                    if run_preagg {
                        opened_arm = a;
                        run_preagg = should_run;
                    }
                    if !run_preagg {
                        dec.mode = 0;
                    }
                    let run_with_bail = |f: &mut TwoFold| -> Result<bool, SiftError> {
                        crate::guard::call_host(|_| pg::sift_two_pg_bind_star(dec.bail_no_cube, (plan_at(a)).cast()))?;

                        super::ops_exec::preaggregate(
                            st_ptr,
                            &mut *estate,
                            subs[a as usize].cast::<sift_pg_base::sys::pg::SubqueryScanState>().as_mut(),
                            &mut *csss[a as usize].cast(),
                            &mut *ists[a as usize].cast(),
                            &*spec,
                            &*plan_at(a).cast(),
                            hash.as_mut(),
                            f,
                            dec.allow_bail,
                        )
                    };
                    if dec.mode == 1 {
                        if a == pair_a0 {
                            if fold.is_null() {
                                fold = two_open_fold_inner(st_ptr)?;
                            }
                            let mut left_id = 0;

                            crate::guard::call_host(|_| {
                                pg::sift_two_pg_dist_id((plan_at(pair_a0)).cast(), &mut left_id)
                            })?;
                            let mut right_id = 0;

                            crate::guard::call_host(|_| {
                                pg::sift_two_pg_dist_id((plan_at(pair_a1)).cast(), &mut right_id)
                            })?;

                            sift_two_fold_add_dist_pieces(fold.as_mut(), left_id | right_id);
                        }
                        run_preagg = run_with_bail(&mut *fold)?;
                        if !run_preagg {
                            sift_two_drop_fold(st_ptr)?;
                            fold = ptr::null_mut();
                        }
                    } else if dec.mode == 2 {
                        if fold.is_null() {
                            fold = two_open_fold_inner(st_ptr)?;
                        }
                        run_preagg = run_with_bail(&mut *fold)?;
                        if !run_preagg && dec.defer {
                            sift_two_drop_fold(st_ptr)?;
                            fold = ptr::null_mut();
                        }
                    } else if dec.mode == 3 {
                        let mut spec_ptr = core::ptr::null_mut();
                        let mut fold_ptr = core::ptr::null_mut();

                        crate::guard::call_host(|eb| {
                            pg::sift_two_pg_fold(
                                ndims == 1 && dk0 == TWO_DIM_SPINE_LEFT,
                                dec.bail_no_cube,
                                st_ptr.as_ptr().cast(),
                                (plan_at(a)).cast(),
                                scan_desc.cast(),
                                &mut spec_ptr,
                                &mut fold_ptr,
                                eb,
                            )
                        })?;
                        let outer_spec = spec_ptr.cast::<crate::abi::spec::CSiftAggSpec>();
                        let afold = fold_ptr.cast::<TwoFold>();
                        active_grp = sift_two_fold_group(afold).cast();
                        if !multi {
                            fold = afold;
                            state_tail(st_ptr).group = active_grp;
                        }
                        let used_scope = super::ops_exec::scope_level(
                            st_ptr,
                            &*estate,
                            &mut *(ists[a as usize]).cast(),
                            &mut *(csss[a as usize]).cast(),
                            &*outer_spec,
                            &mut *active_grp.cast(),
                            &*plan_at(a).cast(),
                            hash.as_mut(),
                            list_nth_ptr(st_arms.cast::<PgList>().as_ref(), a)
                                .cast::<sift_pg_base::sys::pg::PlanState>()
                                .as_mut(),
                        )?;
                        run_preagg = used_scope
                            || super::ops_exec::preaggregate(
                                st_ptr,
                                &mut *estate,
                                subs[a as usize].cast::<sift_pg_base::sys::pg::SubqueryScanState>().as_mut(),
                                &mut *csss[a as usize].cast(),
                                &mut *ists[a as usize].cast(),
                                &*outer_spec,
                                &*plan_at(a).cast(),
                                hash.as_mut(),
                                &mut *afold,
                                dec.allow_bail,
                            )?;
                        if !run_preagg {
                            if !multi {
                                fold = ptr::null_mut();
                            }
                            state_tail(st_ptr).group = ptr::null_mut();

                            super::ops::free_group(&mut *active_grp.cast())?;
                        }
                        if run_preagg && multi {
                            super::fold::sift_rs_two_fold_finish(&mut *afold)?;
                            let folded_group = (&mut *afold).group;
                            let st = state_tail(st_ptr);
                            st.cells += sift_two_fold_cells(&*afold);
                            let idx = st.n_arm_groups as usize;

                            *st.arm_groups.add(idx) = folded_group;
                            st.n_arm_groups += 1;
                        }
                        active_grp = ptr::null_mut();
                    }
                    if opened_arm >= 0 {
                        super::ops_exec::clear_star(&mut *(ists[a as usize]).cast(), run_preagg)?;
                        opened_arm = -1;
                    }
                    if !run_preagg {
                        let arm = list_nth_ptr(st_arms.cast::<PgList>().as_ref(), a);
                        if !multi && hash.is_null() {
                            bailed = true;
                            break;
                        }
                        if has_pair && a == pair_a0 {
                            eligible = pg_bms_del_member(eligible.as_mut(), pair_a1)?;
                        }
                        let raises = super::ops_exec::projection_raises(
                            arm.cast::<sift_pg_base::sys::pg::PlanState>().as_ref(),
                        )?;
                        if (dec.defer || (multi && pg_bms_is_member(a, shared_bailed.as_ref()))) && !raises {
                            rem_arms = (pg_lappend(rem_arms.cast::<PgList>().as_mut(), arm)?).cast();
                            rem_ids = pg_lappend_int(rem_ids.as_mut(), arm_id_of(a))?;
                            continue;
                        }
                        for &ob in order.iter().take(nord as usize).skip(oi + 1) {
                            if pg_bms_is_member(ob, eligible.as_ref()) {
                                super::ops_exec::detach_arm(&mut *(ists[ob as usize]).cast())?;
                            }
                        }
                        if fold.is_null() {
                            fold = two_open_fold_inner(st_ptr)?;
                        }
                        for pend in crate::abi::pg_leaves::list_iter_ptr::<u8>(rem_arms.cast()) {
                            super::fold::two_fold_arm(&mut *fold, &mut *pend.cast(), hash.as_mut())?;
                        }
                        pg_list_free(rem_arms.cast::<PgList>().as_mut());
                        pg_list_free(rem_ids.as_mut());
                        rem_arms = ptr::null_mut();
                        rem_ids = ptr::null_mut();
                        super::fold::two_fold_arm(&mut *fold, &mut *arm.cast(), hash.as_mut())?;
                    }
                }
                if !bailed {
                    let nrem = list_len(rem_arms.cast::<PgList>().as_ref());
                    let mut stream_fold: *mut TwoFold = ptr::null_mut();
                    if nrem >= 2 {
                        let stream_group = super::ops_exec::run_stream(
                            st_ptr,
                            rem_arms.cast::<PgList>().as_mut(),
                            rem_ids.as_mut(),
                            if !hash.is_null() { dm0.cast::<PgList>().as_mut() } else { None },
                            hash.as_mut(),
                            fold.as_mut(),
                        )?;
                        stream_fold = stream_group.cast::<TwoFold>();
                    }
                    if !stream_fold.is_null() {
                        fold = stream_fold;
                    } else {
                        if fold.is_null() {
                            fold = two_open_fold_inner(st_ptr)?;
                        }
                        for arm in crate::abi::pg_leaves::list_iter_ptr::<u8>(rem_arms.cast()) {
                            super::fold::two_fold_arm(&mut *fold, &mut *arm.cast(), hash.as_mut())?;
                        }
                    }
                    state_tail(st_ptr).group = sift_two_fold_group(fold).cast();
                    if !hash.is_null() && sift_two_hash_left(&*hash) {
                        two_fold_unmatched(st_ptr, &mut *fold, &mut *hash)?;
                    }
                }
            }
            Ok(())
        })();
        if !active_grp.is_null() && active_grp != state_tail(st_ptr).group {
            let _ = super::ops::free_group(&mut *active_grp.cast())
                .map_err(|e| crate::guard::write_error(ptr::null_mut(), &e));
        }
        if !hash.is_null() {
            sift_two_hash_close(&mut *hash);
        }
        if opened_arm >= 0 {
            let _ = super::ops_exec::close_star(&mut *(ists[opened_arm as usize]).cast())
                .map_err(|e| crate::guard::write_error(ptr::null_mut(), &e));
        }

        pg_list_free(rem_arms.cast::<PgList>().as_mut());

        pg_list_free(rem_ids.as_mut());
        run_res?;
        if bailed {
            return Ok(None);
        }
        fold.as_mut().map(Some).ok_or_else(|| SiftError::invariant("two-stage preaggregation completed without a fold"))
    }
}
