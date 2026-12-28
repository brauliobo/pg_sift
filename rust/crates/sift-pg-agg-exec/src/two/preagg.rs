use crate::abi::pg_leaves::{list_len, list_nth_i32, list_nth_ptr};
use crate::c::sift_host_alloc;
use crate::shared::externs as pg;
use crate::two::abi::{
    CTwoStateTail, SIFT_AGG_MAX_KEYS, TWO_DIM_SPINE_LEFT, pg_bms_add_member, pg_bms_del_member,
    pg_bms_free, pg_bms_is_member, pg_bms_next_member, pg_bms_num_members, pg_expr_type_info,
    pg_lappend, pg_lappend_int, pg_list_free, state_tail,
};
use crate::two::disjoint::{TwoFindPerGranPairArgs, two_find_per_gran_pair};
use crate::two::exec::{sift_two_drop_fold, two_open_fold_inner};
use crate::two::fold::{
    TwoFold, sift_two_fold_add_dist_pieces, sift_two_fold_cells, sift_two_fold_group,
};
use crate::two::hash::{
    CTwoHash, sift_two_hash_close, sift_two_hash_left, sift_two_hash_spilled,
    sift_two_hash_unique_keys,
};
use crate::two::join_plan::{two_fold_hashed, two_fold_unmatched, two_pair_rollup_ok};
use crate::two::plan_exports::{
    CTwoArmRunDecision, SiftRsTwoSelectArmModeArgs, sift_rs_two_build_arm_order,
    sift_rs_two_key_in_all_sets, sift_rs_two_select_arm_mode,
};
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::{PgBitmapset, PgCustomScanState, PgExecutorState, PgList, SiftErrBuf, SiftStatus};
struct PreaggArmPlanArgs<'a0, 'a1, 'a2> {
    st_ptr: *mut PgCustomScanState,
    estate: *mut PgExecutorState,
    arm_idx: c_int,
    arm: *mut c_void,
    id_attno: c_int,
    spine_cell_keys: *mut c_void,
    spine_join_keys: *mut c_void,
    sub_out: &'a0 mut *mut c_void,
    css_out: &'a1 mut *mut c_void,
    ist_out: &'a2 mut *mut c_void,
    plan_ptr: *mut c_void,
    eb: *mut SiftErrBuf,
}
unsafe fn preagg_arm_plan(
    PreaggArmPlanArgs {
        st_ptr,
        estate,
        arm_idx,
        arm,
        id_attno,
        spine_cell_keys,
        spine_join_keys,
        sub_out,
        css_out,
        ist_out,
        plan_ptr,
        eb,
    }: PreaggArmPlanArgs<'_, '_, '_>,
) -> Result<bool, SiftStatus> {
    unsafe {
        if id_attno < 0 {
            return Ok(false);
        }
        let Some((subplan, custom_scan)) = super::ops_exec::inspect_arm(arm.cast())
            .map_err(|e| crate::guard::write_error(eb, &e))?
        else {
            return Ok(false);
        };
        let state = { crate::abi::state::agg_state_tail(custom_scan.cast()) };
        let Some(spec) = ({ state.spec.as_ref() }) else {
            return Ok(false);
        };
        let Some(ext) = ({ spec.ext.as_ref() }) else {
            return Ok(false);
        };
        if !sift_agg_two::exec_plan::preagg_arm_state_ok(
            sift_agg_two::exec_plan::PreaggArmStateOkArgs {
                id_attno,
                ran: state.ran,
                arm_started: state.arm.started,
                has_fallback: !state.fallback.is_null(),
                has_spec: true,
                has_ext: true,
                ext_unnest: ext.unnest,
                par_strategy: spec.par_strategy,
                has_text_index: spec.text_indexoid != 0,
                spec_rows: spec.rows,
                spec_topk: i64::from(spec.topk),
                nsources: state.nsources,
            },
        ) {
            return Ok(false);
        }
        let mut eligible_value = false;
        {
            super::abi::check(pg::sift_two_pg_bind(
                &mut eligible_value,
                i64::from(arm_idx),
                i64::from(id_attno),
                st_ptr.cast(),
                estate.cast(),
                subplan.cast(),
                custom_scan.cast(),
                spine_cell_keys.cast(),
                spine_join_keys.cast(),
                plan_ptr as usize as u64,
                eb,
            ))
        }?;
        if !eligible_value {
            return Ok(false);
        }
        *sub_out = subplan.cast();
        *css_out = custom_scan.cast();
        *ist_out = custom_scan.cast();
        Ok(true)
    }
}
unsafe fn two_spine_unique_for_outer(
    st: &CTwoStateTail,
    hash: *mut CTwoHash,
    eb: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    unsafe {
        if sift_two_hash_unique_keys(hash) {
            return Ok(true);
        }
        let spec = { &*st.spec };
        let nin = list_len(st.inputs);
        let mut exprs: *mut PgList = ptr::null_mut();
        let mut colls = [0u32; SIFT_AGG_MAX_KEYS];
        let mut n = 0usize;
        for k in 0..spec.nkeys {
            let key = { &*spec.key.add(k as usize) };
            if key.derive != 0
                || c_int::from(key.attno) < 1
                || c_int::from(key.attno) > nin
                || !{ sift_rs_two_key_in_all_sets(k, spec.set_mask, spec.nsets) }
            {
                continue;
            }
            let e = list_nth_ptr(st.inputs, c_int::from(key.attno) - 1);
            let usable = {
                super::ops::spine_expr_ok(st.spec.cast(), i64::from(k), e.cast())
                    .map_err(|e| crate::guard::write_error(eb, &e))
            }?;
            if !usable {
                continue;
            }
            let (ety, _, _, ecoll) = { pg_expr_type_info(e, eb) }?;
            if ety != key.typid {
                continue;
            }
            if n >= SIFT_AGG_MAX_KEYS {
                break;
            }
            exprs = { pg_lappend(exprs, e, eb) }?;
            colls[n] = if key.collid != 0 { key.collid } else { ecoll };
            n += 1;
        }
        let res = {
            super::ops_exec::unique_keys(hash.cast(), exprs.cast(), colls.as_mut_ptr().cast())
                .map_err(|e| crate::guard::write_error(eb, &e))
        };
        {
            pg_list_free(exprs)
        };
        res
    }
}
struct RunPreaggArmArgs {
    st_ptr: *mut PgCustomScanState,
    estate: *mut PgExecutorState,
    sub: *mut c_void,
    css: *mut c_void,
    ist: *mut c_void,
    outer_spec: *const crate::abi::spec::CSiftAggSpec,
    plan: *const sift_abi::handles::Plan,
    hash: *mut CTwoHash,
    fold: *mut TwoFold,
    allow_bail: bool,
    eb: *mut SiftErrBuf,
}
unsafe fn run_preagg_arm(
    RunPreaggArmArgs {
        st_ptr,
        estate,
        sub,
        css,
        ist,
        outer_spec,
        plan,
        hash,
        fold,
        allow_bail,
        eb,
    }: RunPreaggArmArgs,
) -> Result<bool, SiftStatus> {
    let completed = unsafe {
        super::ops_exec::preaggregate(super::ops_exec::PreaggregateArgs {
            state: st_ptr,
            estate,
            subplan: sub.cast(),
            custom_scan: css.cast(),
            inner_state: ist.cast(),
            outer_spec: outer_spec.cast_mut().cast(),
            plan_ptr: plan as usize as u64,
            hash_ptr: hash as usize as u64,
            fold_ptr: fold as usize as u64,
            allow_bail,
        })
        .map_err(|e| crate::guard::write_error(eb, &e))
    }?;
    Ok(completed)
}
pub unsafe fn two_run_preagg(
    st_ptr: *mut PgCustomScanState,
    estate: *mut PgExecutorState,
    fold_out: &mut *mut TwoFold,
    eb: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    unsafe {
        let st = { state_tail(st_ptr) };
        let narms = list_len(st.arms);
        if narms < 1 {
            return Ok(false);
        }
        let multi = narms > 1;
        let mut spine_cell_keys: *mut c_void = ptr::null_mut();
        let mut spine_join_keys: *mut c_void = ptr::null_mut();
        let dm0 = if st.ndims == 1 {
            list_nth_ptr(st.dims, 0)
        } else {
            ptr::null_mut()
        };
        let has_mq = if !dm0.is_null() {
            let ops = list_nth_ptr(dm0.cast(), 3);
            !list_nth_ptr(ops.cast(), 3).is_null()
        } else {
            false
        };
        let dk0 = if st.ndims > 0 { *st.dim_kind } else { 0 };
        if !sift_agg_two::exec_plan::preagg_dims_supported(
            st.ndims,
            dk0,
            !st.post.is_null(),
            has_mq,
        ) {
            return Ok(false);
        }
        if !dm0.is_null() {
            spine_cell_keys = list_nth_ptr(dm0.cast(), 1).cast();
            spine_join_keys = list_nth_ptr(dm0.cast(), 2).cast();
        }
        let mut non_disjoint: *mut PgBitmapset = ptr::null_mut();
        for a in 0..narms {
            if !{ pg_bms_is_member(a, st.disjoint_arms) } {
                non_disjoint = { pg_bms_add_member(non_disjoint, a, eb) }?;
            }
        }
        let candidate_pair = { pg_bms_num_members(non_disjoint) } == 2;
        let mut subs = vec![ptr::null_mut(); narms as usize];
        let mut csss = vec![ptr::null_mut(); narms as usize];
        let mut ists = vec![ptr::null_mut(); narms as usize];
        let mut plan_size = 0; // sizeof(SiftTwoExtPlan)
        { super::abi::check(pg::sift_two_pg_size(&mut plan_size)) }?;
        let plan_sz = plan_size as usize;
        let plans_raw = {
            sift_host_alloc(
                st.gcx,
                ptr::null_mut(),
                (narms as usize) * plan_sz,
                0,
                true,
                eb,
            )
        };
        if plans_raw.is_null() {
            {
                pg_bms_free(non_disjoint)
            };
            return Err(SiftStatus::ErrOom);
        }
        let plan_at =
            |a: c_int| -> *mut c_void { plans_raw.byte_add((a as usize) * plan_sz).cast() };
        let arm_id_attnos = st.arm_id_attnos;
        let st_arms = st.arms;
        let len = list_len(arm_id_attnos);
        let arm_id_of = |a: c_int| {
            if (0..len).contains(&a) {
                list_nth_i32(arm_id_attnos, a)
            } else {
                0
            }
        };
        let mut eligible: *mut PgBitmapset = ptr::null_mut();
        for a in 0..narms {
            let arm_disjoint = !multi || { pg_bms_is_member(a, st.disjoint_arms) };
            let raw_id = if !multi { st.id_attno } else { arm_id_of(a) };
            let id_att = if arm_disjoint || candidate_pair {
                raw_id
            } else {
                0
            };
            let arm = list_nth_ptr(st.arms, a);
            if {
                preagg_arm_plan(PreaggArmPlanArgs {
                    st_ptr,
                    estate,
                    arm_idx: a,
                    arm: arm.cast(),
                    id_attno: id_att,
                    spine_cell_keys,
                    spine_join_keys,
                    sub_out: &mut subs[a as usize],
                    css_out: &mut csss[a as usize],
                    ist_out: &mut ists[a as usize],
                    plan_ptr: plan_at(a),
                    eb,
                })
            }? {
                eligible = { pg_bms_add_member(eligible, a, eb) }?;
            }
        }
        let mut has_pair = false;
        let mut pair_a0 = -1;
        let mut pair_a1 = -1;
        let mut pair_sub_ecol = -1;
        let replan_no_dist = |a: c_int,
                              subs: &mut [*mut c_void],
                              csss: &mut [*mut c_void],
                              ists: &mut [*mut c_void],
                              eb_i: *mut SiftErrBuf|
         -> Result<bool, SiftStatus> {
            let arm = list_nth_ptr(st_arms, a);
            if !{
                preagg_arm_plan(PreaggArmPlanArgs {
                    st_ptr,
                    estate,
                    arm_idx: a,
                    arm: arm.cast(),
                    id_attno: 0,
                    spine_cell_keys,
                    spine_join_keys,
                    sub_out: &mut subs[a as usize],
                    css_out: &mut csss[a as usize],
                    ist_out: &mut ists[a as usize],
                    plan_ptr: plan_at(a),
                    eb: eb_i,
                })
            }? {
                return Ok(false);
            }
            let mut dist_id_rewrite_id = 0;
            {
                super::abi::check(pg::sift_two_pg_dist_id(
                    (plan_at(a)).cast(),
                    &mut dist_id_rewrite_id,
                ))
            }?;
            let rewrite_id = dist_id_rewrite_id;
            Ok(rewrite_id == 0)
        };
        if multi && { pg_bms_num_members(non_disjoint) } > 0 {
            has_pair = {
                two_find_per_gran_pair(TwoFindPerGranPairArgs {
                    spec: st.spec,
                    inputs: st.inputs,
                    dims: st.dims,
                    ndims: st.ndims,
                    dim_kind: st.dim_kind,
                    non_disjoint,
                    eligible,
                    plans: plans_raw.cast(),
                    a0_out: &mut pair_a0,
                    a1_out: &mut pair_a1,
                    sub_ecol_out: &mut pair_sub_ecol,
                    eb,
                })
            }?;
            if !has_pair {
                let mut a = -1;
                loop {
                    a = pg_bms_next_member(non_disjoint, a);
                    if a < 0 {
                        break;
                    }
                    if !{ pg_bms_is_member(a, eligible) } {
                        continue;
                    }
                    let mut dist_id_rewrite_id = 0;
                    {
                        super::abi::check(pg::sift_two_pg_dist_id(
                            (plan_at(a)).cast(),
                            &mut dist_id_rewrite_id,
                        ))
                    }?;
                    let rewrite_id = dist_id_rewrite_id;
                    if rewrite_id == 0 {
                        continue;
                    }
                    if !replan_no_dist(a, &mut subs, &mut csss, &mut ists, eb)? {
                        eligible = pg_bms_del_member(eligible, a, eb)?;
                    }
                }
            }
        }
        {
            pg_bms_free(non_disjoint)
        };
        if { pg_bms_num_members(eligible) } == 0 {
            return Ok(false);
        }
        let mut order = vec![0; narms as usize];
        let nord =
            { sift_rs_two_build_arm_order(narms, has_pair, pair_a0, pair_a1, order.as_mut_ptr()) };
        let mut fold: *mut TwoFold = ptr::null_mut();
        let mut hash: *mut CTwoHash = ptr::null_mut();
        let mut active_grp: *mut c_void = ptr::null_mut();
        let mut opened_arm: c_int = -1;
        let mut rem_arms: *mut c_void = ptr::null_mut();
        let mut rem_ids: *mut PgList = ptr::null_mut();
        let mut bailed = false;
        let (custom_ps, scan_desc) = { super::abi::scan_slots(st_ptr.cast()) }?;
        let run_res = (|| -> Result<(), SiftStatus> {
            if st.ndims == 1 {
                let new_hash = {
                    super::abi::output(|out| {
                        super::hash::sift_rs_two_hash_new(
                            dm0.cast(),
                            list_nth_ptr(custom_ps.cast(), 0).cast(),
                            st.hash_cx,
                            st.gcx,
                            true,
                            out,
                            &mut *eb,
                        )
                    })
                }?;
                hash = new_hash;
                if sift_two_hash_spilled(hash) {
                    eligible = ptr::null_mut();
                    has_pair = false;
                } else {
                    let unique_spine = { two_spine_unique_for_outer(st, hash, eb) }?;
                    if !unique_spine {
                        for a in 0..narms {
                            if pg_bms_is_member(a, eligible) {
                                let mut dist_id_rewrite_id = 0;
                                {
                                    super::abi::check(pg::sift_two_pg_dist_id(
                                        (plan_at(a)).cast(),
                                        &mut dist_id_rewrite_id,
                                    ))
                                }?;
                                let rewrite_id = dist_id_rewrite_id;
                                if rewrite_id != 0
                                    && !replan_no_dist(a, &mut subs, &mut csss, &mut ists, eb)?
                                {
                                    eligible = pg_bms_del_member(eligible, a, eb)?;
                                }
                            }
                        }
                    }
                    if has_pair
                        && (!{ pg_bms_is_member(pair_a0, eligible) }
                            || !{ pg_bms_is_member(pair_a1, eligible) })
                    {
                        eligible = {
                            pg_bms_del_member(
                                pg_bms_del_member(eligible, pair_a0, eb)?,
                                pair_a1,
                                eb,
                            )?
                        };
                        has_pair = false;
                    }
                }
                if { pg_bms_num_members(eligible) } == 0 {
                    fold = { two_open_fold_inner(st_ptr, &mut *eb) }?;
                    { two_fold_hashed(st_ptr, fold, hash, eb) }?;
                }
            }
            if { pg_bms_num_members(eligible) } > 0 {
                let mut shared_done: *mut PgBitmapset = ptr::null_mut();
                let mut shared_bailed: *mut PgBitmapset = ptr::null_mut();
                let mut data_bailed = false;
                if has_pair {
                    let rok = {
                        two_pair_rollup_ok(
                            st.spec,
                            ists[pair_a0 as usize],
                            ists[pair_a1 as usize],
                            plan_at(pair_a0),
                            plan_at(pair_a1),
                            pair_sub_ecol,
                            eb,
                        )
                    }?;
                    {
                        super::abi::check(pg::sift_two_pg_disjoint(
                            rok,
                            i64::from(pair_sub_ecol),
                            (ists[pair_a0 as usize]).cast(),
                            (plan_at(pair_a0)).cast(),
                            (plan_at(pair_a1)).cast(),
                            st.gcx.cast(),
                        ))
                    }?;
                }
                if !multi || { pg_bms_num_members(eligible) } >= 2 {
                    {
                        super::ops_exec::run_cohorts(super::ops_exec::RunCohortsArgs {
                            state: st_ptr,
                            estate,
                            order: order.as_ptr().cast_mut().cast(),
                            eligible,
                            subs: subs.as_mut_ptr().cast(),
                            scans: csss.as_mut_ptr().cast(),
                            states: ists.as_mut_ptr() as usize as u64,
                            specs: plans_raw as usize as u64,
                            plans: hash as usize as u64,
                            hashes: (&raw mut fold) as usize as u64,
                            folds: (&raw mut shared_done) as usize as u64,
                            groups: (&raw mut shared_bailed) as usize as u64,
                            first: i64::from(nord),
                            last: i64::from(narms),
                            start: i64::from(pair_a0),
                            end: i64::from(pair_a1),
                            allow_bail: has_pair,
                        })
                        .map_err(|e| crate::guard::write_error(eb, &e))
                    }?;
                    if !multi {
                        {
                            pg_bms_free(shared_bailed)
                        };
                        shared_bailed = ptr::null_mut();
                    }
                }
                for oi in 0..nord as usize {
                    let a = order[oi];
                    if pg_bms_is_member(a, shared_done) {
                        continue;
                    }
                    let mut run_preagg = { pg_bms_is_member(a, eligible) }
                        && !{ pg_bms_is_member(a, shared_bailed) };
                    let mut dec = CTwoArmRunDecision::default();
                    {
                        sift_rs_two_select_arm_mode(SiftRsTwoSelectArmModeArgs {
                            multi,
                            is_disjoint: pg_bms_is_member(a, st.disjoint_arms),
                            has_pair,
                            pair_a0,
                            pair_a1,
                            arm_idx: a,
                            has_fold: !fold.is_null(),
                            has_hash: !hash.is_null(),
                            run_preagg,
                            out: &mut dec,
                        });
                    }
                    if run_preagg && dec.defer && data_bailed && !rem_arms.is_null() {
                        let arm = list_nth_ptr(st.arms, a);
                        let can_add = {
                            super::ops_exec::stream_can_add(
                                rem_arms.cast(),
                                rem_ids,
                                arm.cast(),
                                st.gcx.cast(),
                                i64::from(arm_id_of(a)),
                            )
                            .map_err(|e| crate::guard::write_error(eb, &e))
                        }?;
                        if can_add {
                            run_preagg = false;
                        }
                    }
                    let mut should_run = false;
                    {
                        super::abi::check(pg::sift_two_pg_bail(
                            run_preagg,
                            &mut should_run,
                            i64::from(a),
                            st_ptr.cast(),
                            (ists[a as usize]).cast(),
                            (plan_at(a)).cast(),
                            (&raw mut data_bailed).cast(),
                            hash.cast(),
                            eb,
                        ))
                    }?;
                    if run_preagg {
                        opened_arm = a;
                        run_preagg = should_run;
                    }
                    if !run_preagg {
                        dec.mode = 0;
                    }
                    let run_with_bail =
                        |f: *mut TwoFold, eb_in: *mut SiftErrBuf| -> Result<bool, SiftStatus> {
                            {
                                super::abi::check(pg::sift_two_pg_bind_star(
                                    dec.bail_no_cube,
                                    (plan_at(a)).cast(),
                                ))
                            }?;
                            {
                                run_preagg_arm(RunPreaggArmArgs {
                                    st_ptr,
                                    estate,
                                    sub: subs[a as usize],
                                    css: csss[a as usize],
                                    ist: (ists[a as usize]).cast(),
                                    outer_spec: st.spec,
                                    plan: plan_at(a).cast(),
                                    hash,
                                    fold: f,
                                    allow_bail: dec.allow_bail,
                                    eb: eb_in,
                                })
                            }
                        };
                    if dec.mode == 1 {
                        if a == pair_a0 {
                            if fold.is_null() {
                                fold = { two_open_fold_inner(st_ptr, &mut *eb) }?;
                            }
                            let mut left_id = 0;
                            {
                                super::abi::check(pg::sift_two_pg_dist_id(
                                    (plan_at(pair_a0)).cast(),
                                    &mut left_id,
                                ))
                            }?;
                            let mut right_id = 0;
                            {
                                super::abi::check(pg::sift_two_pg_dist_id(
                                    (plan_at(pair_a1)).cast(),
                                    &mut right_id,
                                ))
                            }?;
                            {
                                sift_two_fold_add_dist_pieces(fold, left_id | right_id)
                            };
                        }
                        run_preagg = run_with_bail(fold, eb)?;
                        if !run_preagg {
                            fold = sift_two_drop_fold(st_ptr);
                        }
                    } else if dec.mode == 2 {
                        if fold.is_null() {
                            fold = { two_open_fold_inner(st_ptr, &mut *eb) }?;
                        }
                        run_preagg = run_with_bail(fold, eb)?;
                        if !run_preagg && dec.defer {
                            fold = sift_two_drop_fold(st_ptr);
                        }
                    } else if dec.mode == 3 {
                        let mut spec_ptr = core::ptr::null_mut();
                        let mut fold_ptr = core::ptr::null_mut();
                        {
                            super::abi::check(pg::sift_two_pg_fold(
                                st.ndims == 1 && dk0 == TWO_DIM_SPINE_LEFT,
                                dec.bail_no_cube,
                                st_ptr.cast(),
                                (plan_at(a)).cast(),
                                scan_desc.cast(),
                                &mut spec_ptr,
                                &mut fold_ptr,
                                eb,
                            ))
                        }?;
                        let outer_spec = spec_ptr.cast::<crate::abi::spec::CSiftAggSpec>();
                        let afold = fold_ptr.cast::<TwoFold>();
                        active_grp = sift_two_fold_group(afold).cast();
                        if !multi {
                            fold = afold;
                            st.group = active_grp;
                        }
                        let used_scope = {
                            super::ops_exec::scope_level(super::ops_exec::ScopeLevelArgs {
                                state: st_ptr,
                                estate,
                                inner_state: (ists[a as usize]).cast(),
                                custom_scan: (csss[a as usize]).cast(),
                                outer_spec: outer_spec.cast(),
                                active_group: active_grp.cast(),
                                plan_ptr: plan_at(a) as usize as u64,
                                hash_ptr: hash as usize as u64,
                                arm_ptr: list_nth_ptr(st.arms, a) as usize as u64,
                            })
                            .map_err(|e| crate::guard::write_error(eb, &e))
                        }?;
                        run_preagg = used_scope || {
                            run_preagg_arm(RunPreaggArmArgs {
                                st_ptr,
                                estate,
                                sub: subs[a as usize],
                                css: csss[a as usize],
                                ist: (ists[a as usize]).cast(),
                                outer_spec,
                                plan: plan_at(a).cast(),
                                hash,
                                fold: afold,
                                allow_bail: dec.allow_bail,
                                eb,
                            })
                        }?;
                        if !run_preagg {
                            if !multi {
                                fold = ptr::null_mut();
                            }
                            st.group = ptr::null_mut();
                            {
                                super::ops::free_group(active_grp.cast())
                                    .map_err(|e| crate::guard::write_error(eb, &e))
                            }?;
                        }
                        if run_preagg && multi {
                            let folded_group = {
                                super::abi::output(|out| {
                                    super::fold::sift_rs_two_fold_finish(afold, out, &mut *eb)
                                })
                            }?;
                            st.cells += sift_two_fold_cells(afold);
                            let idx = st.n_arm_groups as usize;
                            {
                                *st.arm_groups.add(idx) = folded_group
                            };
                            st.n_arm_groups += 1;
                        }
                        active_grp = ptr::null_mut();
                    }
                    if opened_arm >= 0 {
                        {
                            super::ops_exec::clear_star((ists[a as usize]).cast(), run_preagg)
                                .map_err(|e| crate::guard::write_error(eb, &e))
                        }?;
                        opened_arm = -1;
                    }
                    if !run_preagg {
                        let arm = list_nth_ptr(st.arms, a);
                        if !multi && hash.is_null() {
                            bailed = true;
                            break;
                        }
                        if has_pair && a == pair_a0 {
                            eligible = pg_bms_del_member(eligible, pair_a1, eb)?;
                        }
                        let raises = {
                            super::ops_exec::projection_raises(arm.cast())
                                .map_err(|e| crate::guard::write_error(eb, &e))
                        }?;
                        if (dec.defer || (multi && { pg_bms_is_member(a, shared_bailed) }))
                            && !raises
                        {
                            rem_arms = ({ pg_lappend(rem_arms.cast(), arm, eb) }?).cast();
                            rem_ids = { pg_lappend_int(rem_ids, arm_id_of(a), eb) }?;
                            continue;
                        }
                        for &ob in order.iter().take(nord as usize).skip(oi + 1) {
                            if pg_bms_is_member(ob, eligible) {
                                {
                                    super::ops_exec::detach_arm((ists[ob as usize]).cast())
                                        .map_err(|e| crate::guard::write_error(eb, &e))
                                }?;
                            }
                        }
                        if fold.is_null() {
                            fold = { two_open_fold_inner(st_ptr, &mut *eb) }?;
                        }
                        let nrem = list_len(rem_arms.cast());
                        for ri in 0..nrem {
                            let pend = list_nth_ptr(rem_arms.cast(), ri);
                            super::abi::check(super::fold::sift_rs_two_fold_arm(
                                fold,
                                pend.cast(),
                                hash.cast(),
                                &mut *eb,
                            ))?;
                        }
                        {
                            pg_list_free(rem_arms.cast())
                        };
                        {
                            pg_list_free(rem_ids)
                        };
                        rem_arms = ptr::null_mut();
                        rem_ids = ptr::null_mut();
                        {
                            super::abi::check(super::fold::sift_rs_two_fold_arm(
                                fold,
                                arm.cast(),
                                hash.cast(),
                                &mut *eb,
                            ))
                        }?;
                    }
                }
                if !bailed {
                    let nrem = list_len(rem_arms.cast());
                    let mut stream_fold: *mut TwoFold = ptr::null_mut();
                    if nrem >= 2 {
                        let stream_group = {
                            super::ops_exec::run_stream(
                                st_ptr,
                                rem_arms.cast(),
                                rem_ids,
                                if !hash.is_null() {
                                    dm0
                                } else {
                                    ptr::null_mut()
                                },
                                hash.cast(),
                                fold.cast(),
                            )
                            .map_err(|e| crate::guard::write_error(eb, &e))
                        }?;
                        stream_fold = stream_group.cast::<TwoFold>();
                    }
                    if !stream_fold.is_null() {
                        fold = stream_fold;
                    } else {
                        if fold.is_null() {
                            fold = { two_open_fold_inner(st_ptr, &mut *eb) }?;
                        }
                        for ri in 0..nrem {
                            let arm = list_nth_ptr(rem_arms.cast(), ri);
                            super::abi::check(super::fold::sift_rs_two_fold_arm(
                                fold,
                                arm.cast(),
                                hash.cast(),
                                &mut *eb,
                            ))?;
                        }
                    }
                    st.group = sift_two_fold_group(fold).cast();
                    if !hash.is_null() && { sift_two_hash_left(hash) } {
                        { two_fold_unmatched(st_ptr, fold, hash, eb) }?;
                    }
                }
            }
            Ok(())
        })();
        if !active_grp.is_null() && active_grp != st.group {
            let _ = {
                super::ops::free_group(active_grp.cast())
                    .map_err(|e| crate::guard::write_error(ptr::null_mut(), &e))
            };
        }
        if !hash.is_null() {
            {
                sift_two_hash_close(hash)
            };
        }
        if opened_arm >= 0 {
            let _ = {
                super::ops_exec::close_star((ists[opened_arm as usize]).cast())
                    .map_err(|e| crate::guard::write_error(ptr::null_mut(), &e))
            };
        }
        {
            pg_list_free(rem_arms.cast())
        };
        {
            pg_list_free(rem_ids)
        };
        run_res?;
        if bailed {
            return Ok(false);
        }
        *fold_out = fold;
        Ok(true)
    }
}
