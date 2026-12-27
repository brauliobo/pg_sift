//! Rust preaggregate arm orchestration for Sift Two-Level Aggregate,
//! split from `two_exec_api.rs`.

use crate::abi::pg_leaves::list_len;
use crate::abi::pg_leaves::list_nth_i32;
use crate::abi::pg_leaves::list_nth_ptr;
use core::ffi::{c_int, c_void};
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};

use crate::c_host::sift_host_alloc;
use crate::shared::pg_host::{CTgvIo, TWO_OP_EXEC, TWO_OP_EXTPLAN, TWO_OP_STATE_CSS};
use crate::two::abi::{
    CTwoStateTail, SIFT_AGG_MAX_KEYS, TWO_DIM_SPINE_LEFT, pg_bms_add_member, pg_bms_del_member,
    pg_bms_free, pg_bms_is_member, pg_bms_next_member, pg_bms_num_members, pg_expr_type_info,
    pg_lappend, pg_lappend_int, pg_list_free, state_tail, two_call,
};
use crate::two::disjoint::two_find_per_gran_pair;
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
    CTwoArmRunDecision, sift_rs_two_build_arm_order, sift_rs_two_key_in_all_sets,
    sift_rs_two_preagg_arm_state_ok, sift_rs_two_preagg_dims_ok, sift_rs_two_select_arm_mode,
};

unsafe fn preagg_arm_plan(
    st_ptr: *mut c_void,
    estate: *mut c_void,
    arm_idx: c_int,
    arm: *mut c_void,
    id_attno: c_int,
    spine_cell_keys: *mut c_void,
    spine_join_keys: *mut c_void,
    sub_out: &mut *mut c_void,
    css_out: &mut *mut c_void,
    ist_out: &mut *mut c_void,
    plan_ptr: *mut c_void,
    eb: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    if id_attno < 0 {
        return Ok(false);
    }
    let Some((subplan, custom_scan)) = super::ops_exec::inspect_arm(arm)
        .map_err(|e| unsafe { crate::guard::write_error(eb, &e) })?
    else {
        return Ok(false);
    };
    let state = unsafe { crate::abi::state::agg_state_tail(custom_scan) };
    let Some(spec) = (unsafe { state.spec.as_ref() }) else {
        return Ok(false);
    };
    let Some(ext) = (unsafe { spec.ext.as_ref() }) else {
        return Ok(false);
    };
    if !sift_rs_two_preagg_arm_state_ok(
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
    let mut pio = CTgvIo::default()
        .integers(&[8, i64::from(arm_idx), i64::from(id_attno)])
        .pointers(&[
            st_ptr,
            estate,
            subplan,
            custom_scan,
            spine_cell_keys,
            spine_join_keys,
        ])
        .unsigned(&[plan_ptr as usize as u64]);
    unsafe { two_call(TWO_OP_EXTPLAN, &mut pio, eb) }?;
    let [eligible_value, ..] = pio.b;
    if !eligible_value {
        return Ok(false);
    }
    *sub_out = subplan;
    *css_out = custom_scan;
    *ist_out = custom_scan;
    Ok(true)
}

unsafe fn two_spine_unique_for_outer(
    st: &CTwoStateTail,
    hash: *mut CTwoHash,
    eb: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    if unsafe { sift_two_hash_unique_keys(hash) } {
        return Ok(true);
    }
    // SAFETY: `st.spec` is valid.
    let spec = unsafe { &*st.spec };
    let nin = list_len(st.inputs);
    let mut exprs: *mut c_void = ptr::null_mut();
    let mut colls = [0u32; SIFT_AGG_MAX_KEYS];
    let mut n = 0usize;
    for k in 0..spec.nkeys {
        let key = unsafe { &*spec.key.add(k as usize) };
        if key.derive != 0
            || c_int::from(key.attno) < 1
            || c_int::from(key.attno) > nin
            || !unsafe { sift_rs_two_key_in_all_sets(k, spec.set_mask, spec.nsets) }
        {
            continue;
        }
        let e = list_nth_ptr(st.inputs, c_int::from(key.attno) - 1);
        let usable = unsafe {
            super::ops::spine_expr_ok(st.spec.cast(), i64::from(k), e)
                .map_err(|e| crate::guard::write_error(eb, &e))
        }?;
        if !usable {
            continue;
        }
        let (ety, _, _, ecoll) = unsafe { pg_expr_type_info(e, eb) }?;
        if ety != key.typid {
            continue;
        }
        if n >= SIFT_AGG_MAX_KEYS {
            break;
        }
        exprs = unsafe { pg_lappend(exprs, e, eb) }?;
        colls[n] = if key.collid != 0 { key.collid } else { ecoll };
        n += 1;
    }
    let res = unsafe {
        super::ops_exec::unique_keys(hash.cast(), exprs, colls.as_mut_ptr().cast())
            .map_err(|e| crate::guard::write_error(eb, &e))
    };
    unsafe { pg_list_free(exprs) };
    res
}

#[allow(clippy::too_many_arguments)]
unsafe fn run_preagg_arm(
    st_ptr: *mut c_void,
    estate: *mut c_void,
    sub: *mut c_void,
    css: *mut c_void,
    ist: *mut c_void,
    outer_spec: *const crate::abi::spec::CSiftAggSpec,
    plan: *const c_void,
    hash: *mut CTwoHash,
    fold: *mut TwoFold,
    allow_bail: bool,
    eb: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    let completed = unsafe {
        super::ops_exec::preaggregate(
            st_ptr,
            estate,
            sub,
            css,
            ist,
            outer_spec.cast_mut().cast(),
            plan as usize as u64,
            hash as usize as u64,
            fold as usize as u64,
            allow_bail,
        )
        .map_err(|e| crate::guard::write_error(eb, &e))
    }?;
    Ok(completed)
}

pub unsafe fn two_run_preagg(
    st_ptr: *mut c_void,
    estate: *mut c_void,
    fold_out: &mut *mut TwoFold,
    eb: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    let st = unsafe { state_tail(st_ptr) };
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
        let ops = list_nth_ptr(dm0, 3);
        !list_nth_ptr(ops, 3).is_null()
    } else {
        false
    };
    let dk0 = if st.ndims > 0 {
        unsafe { *st.dim_kind }
    } else {
        0
    };
    if !sift_rs_two_preagg_dims_ok(st.ndims, dk0, !st.post.is_null(), has_mq) {
        return Ok(false);
    }
    if !dm0.is_null() {
        spine_cell_keys = list_nth_ptr(dm0, 1);
        spine_join_keys = list_nth_ptr(dm0, 2);
    }
    let mut non_disjoint: *mut c_void = ptr::null_mut();
    for a in 0..narms {
        if !unsafe { pg_bms_is_member(a, st.disjoint_arms) } {
            non_disjoint = unsafe { pg_bms_add_member(non_disjoint, a, eb) }?;
        }
    }
    let candidate_pair = unsafe { pg_bms_num_members(non_disjoint) } == 2;
    let mut subs = vec![ptr::null_mut(); narms as usize];
    let mut csss = vec![ptr::null_mut(); narms as usize];
    let mut ists = vec![ptr::null_mut(); narms as usize];
    let mut sz_io = CTgvIo::default().integers(&[9]); // sizeof(SiftTwoExtPlan)
    unsafe { two_call(TWO_OP_EXTPLAN, &mut sz_io, eb) }?;
    let [plan_size, ..] = sz_io.u;
    let plan_sz = plan_size as usize;
    let plans_raw = unsafe {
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
        unsafe { pg_bms_free(non_disjoint) };
        return Err(SiftStatus::ErrOom);
    }
    let plan_at = |a: c_int| -> *mut c_void {
        // SAFETY: `plans_raw` covers `narms * plan_sz` bytes.
        unsafe { plans_raw.cast::<u8>().add((a as usize) * plan_sz).cast() }
    };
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
    let mut eligible: *mut c_void = ptr::null_mut();
    for a in 0..narms {
        let arm_disjoint = !multi || unsafe { pg_bms_is_member(a, st.disjoint_arms) };
        let raw_id = if !multi { st.id_attno } else { arm_id_of(a) };
        let id_att = if arm_disjoint || candidate_pair {
            raw_id
        } else {
            0
        };
        let arm = list_nth_ptr(st.arms, a);
        if unsafe {
            preagg_arm_plan(
                st_ptr,
                estate,
                a,
                arm,
                id_att,
                spine_cell_keys,
                spine_join_keys,
                &mut subs[a as usize],
                &mut csss[a as usize],
                &mut ists[a as usize],
                plan_at(a),
                eb,
            )
        }? {
            eligible = unsafe { pg_bms_add_member(eligible, a, eb) }?;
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
        if !unsafe {
            preagg_arm_plan(
                st_ptr,
                estate,
                a,
                arm,
                0,
                spine_cell_keys,
                spine_join_keys,
                &mut subs[a as usize],
                &mut csss[a as usize],
                &mut ists[a as usize],
                plan_at(a),
                eb_i,
            )
        }? {
            return Ok(false);
        }
        let mut rio = CTgvIo::default().integers(&[10]).pointers(&[plan_at(a)]);
        unsafe { two_call(TWO_OP_EXTPLAN, &mut rio, eb_i) }?;
        let [rewrite_id, ..] = rio.u;
        Ok(rewrite_id == 0)
    };
    if multi && unsafe { pg_bms_num_members(non_disjoint) } > 0 {
        has_pair = unsafe {
            two_find_per_gran_pair(
                st.spec,
                st.inputs,
                st.dims,
                st.ndims,
                st.dim_kind,
                non_disjoint,
                eligible,
                plans_raw,
                &mut pair_a0,
                &mut pair_a1,
                &mut pair_sub_ecol,
                eb,
            )
        }?;
        if !has_pair {
            let mut a = -1;
            loop {
                a = unsafe { pg_bms_next_member(non_disjoint, a) };
                if a < 0 {
                    break;
                }
                if !unsafe { pg_bms_is_member(a, eligible) } {
                    continue;
                }
                let mut rio = CTgvIo::default().integers(&[10]).pointers(&[plan_at(a)]);
                unsafe { two_call(TWO_OP_EXTPLAN, &mut rio, eb) }?;
                let [rewrite_id, ..] = rio.u;
                if rewrite_id == 0 {
                    continue;
                }
                if !replan_no_dist(a, &mut subs, &mut csss, &mut ists, eb)? {
                    eligible = unsafe { pg_bms_del_member(eligible, a, eb)? };
                }
            }
        }
    }
    unsafe { pg_bms_free(non_disjoint) };
    if unsafe { pg_bms_num_members(eligible) } == 0 {
        return Ok(false);
    }
    let mut order = vec![0; narms as usize];
    let nord = unsafe {
        sift_rs_two_build_arm_order(narms, has_pair, pair_a0, pair_a1, order.as_mut_ptr())
    };
    let mut fold: *mut TwoFold = ptr::null_mut();
    let mut hash: *mut CTwoHash = ptr::null_mut();
    let mut active_grp: *mut c_void = ptr::null_mut();
    let mut opened_arm: c_int = -1;
    let mut rem_arms: *mut c_void = ptr::null_mut();
    let mut rem_ids: *mut c_void = ptr::null_mut();
    let mut bailed = false;

    let mut cio = CTgvIo::default().integers(&[0]).pointers(&[st_ptr]);
    unsafe { two_call(TWO_OP_STATE_CSS, &mut cio, eb) }?;
    let [_, custom_plans, descriptor, ..] = cio.p;
    let custom_ps = custom_plans;
    let scan_desc = descriptor;

    let run_res = (|| -> Result<(), SiftStatus> {
        if st.ndims == 1 {
            let new_hash = unsafe {
                super::abi::output(|out| {
                    super::hash::sift_rs_two_hash_new(
                        dm0,
                        list_nth_ptr(custom_ps, 0),
                        st.hash_cx,
                        st.gcx.cast(),
                        true,
                        out,
                        eb,
                    )
                })
            }?;
            hash = new_hash;
            if unsafe { sift_two_hash_spilled(hash) } {
                eligible = ptr::null_mut();
                has_pair = false;
            } else {
                let unique_spine = unsafe { two_spine_unique_for_outer(st, hash, eb) }?;
                if !unique_spine {
                    for a in 0..narms {
                        if unsafe { pg_bms_is_member(a, eligible) } {
                            let mut rio = CTgvIo::default().integers(&[10]).pointers(&[plan_at(a)]);
                            unsafe { two_call(TWO_OP_EXTPLAN, &mut rio, eb) }?;
                            let [rewrite_id, ..] = rio.u;
                            if rewrite_id != 0
                                && !replan_no_dist(a, &mut subs, &mut csss, &mut ists, eb)?
                            {
                                eligible = unsafe { pg_bms_del_member(eligible, a, eb)? };
                            }
                        }
                    }
                }
                if has_pair
                    && (!unsafe { pg_bms_is_member(pair_a0, eligible) }
                        || !unsafe { pg_bms_is_member(pair_a1, eligible) })
                {
                    eligible = unsafe {
                        pg_bms_del_member(pg_bms_del_member(eligible, pair_a0, eb)?, pair_a1, eb)?
                    };
                    has_pair = false;
                }
            }
            if unsafe { pg_bms_num_members(eligible) } == 0 {
                fold = unsafe { two_open_fold_inner(st_ptr, eb) }?;
                unsafe { two_fold_hashed(st_ptr, fold, hash, eb) }?;
            }
        }
        if unsafe { pg_bms_num_members(eligible) } > 0 {
            let mut shared_done: *mut c_void = ptr::null_mut();
            let mut shared_bailed: *mut c_void = ptr::null_mut();
            let mut data_bailed = false;
            if has_pair {
                let rok = unsafe {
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
                let mut pio = CTgvIo::default()
                    .integers(&[11, i64::from(pair_sub_ecol)])
                    .pointers(&[
                        ists[pair_a0 as usize],
                        plan_at(pair_a0),
                        plan_at(pair_a1),
                        st.gcx.cast(),
                    ])
                    .flags(&[rok]);
                unsafe { two_call(TWO_OP_EXTPLAN, &mut pio, eb) }?;
            }
            if !multi || unsafe { pg_bms_num_members(eligible) } >= 2 {
                let preopened = unsafe {
                    super::ops_exec::run_cohorts(
                        st_ptr,
                        estate,
                        order.as_ptr().cast_mut().cast(),
                        eligible,
                        subs.as_mut_ptr().cast(),
                        csss.as_mut_ptr().cast(),
                        ists.as_mut_ptr() as usize as u64,
                        plans_raw as usize as u64,
                        hash as usize as u64,
                        (&raw mut fold) as usize as u64,
                        (&raw mut shared_done) as usize as u64,
                        (&raw mut shared_bailed) as usize as u64,
                        i64::from(nord),
                        i64::from(narms),
                        i64::from(pair_a0),
                        i64::from(pair_a1),
                        has_pair,
                    )
                    .map_err(|e| crate::guard::write_error(eb, &e))
                }?;
                if !multi && !preopened {
                    unsafe { pg_bms_free(shared_bailed) };
                    shared_bailed = ptr::null_mut();
                }
            }
            for oi in 0..nord as usize {
                let a = order[oi];
                if unsafe { pg_bms_is_member(a, shared_done) } {
                    continue;
                }
                let mut run_preagg = unsafe { pg_bms_is_member(a, eligible) }
                    && !unsafe { pg_bms_is_member(a, shared_bailed) };
                let mut dec = CTwoArmRunDecision::default();
                unsafe {
                    sift_rs_two_select_arm_mode(
                        multi,
                        pg_bms_is_member(a, st.disjoint_arms),
                        has_pair,
                        pair_a0,
                        pair_a1,
                        a,
                        !fold.is_null(),
                        !hash.is_null(),
                        run_preagg,
                        &mut dec,
                    );
                }
                if run_preagg && dec.defer && data_bailed && !rem_arms.is_null() {
                    let arm = list_nth_ptr(st.arms, a);
                    let can_add = unsafe {
                        super::ops_exec::stream_can_add(
                            rem_arms,
                            rem_ids,
                            arm,
                            st.gcx.cast(),
                            i64::from(arm_id_of(a)),
                        )
                        .map_err(|e| crate::guard::write_error(eb, &e))
                    }?;
                    if can_add {
                        run_preagg = false;
                    }
                }
                let mut bio = CTgvIo::default()
                    .integers(&[12, i64::from(a)])
                    .pointers(&[
                        st_ptr,
                        ists[a as usize],
                        plan_at(a),
                        (&raw mut data_bailed).cast(),
                        hash.cast(),
                    ])
                    .flags(&[run_preagg]);
                unsafe { two_call(TWO_OP_EXTPLAN, &mut bio, eb) }?;
                if run_preagg {
                    opened_arm = a;
                    let [_, should_run, ..] = bio.b;
                    run_preagg = should_run;
                }
                if !run_preagg {
                    dec.mode = 0;
                }
                let run_with_bail =
                    |f: *mut TwoFold, eb_in: *mut SiftErrBuf| -> Result<bool, SiftStatus> {
                        let mut bnc = CTgvIo::default()
                            .integers(&[13])
                            .pointers(&[plan_at(a)])
                            .flags(&[dec.bail_no_cube]);
                        unsafe { two_call(TWO_OP_EXTPLAN, &mut bnc, eb_in) }?;
                        unsafe {
                            run_preagg_arm(
                                st_ptr,
                                estate,
                                subs[a as usize],
                                csss[a as usize],
                                ists[a as usize],
                                st.spec,
                                plan_at(a),
                                hash,
                                f,
                                dec.allow_bail,
                                eb_in,
                            )
                        }
                    };
                if dec.mode == 1 {
                    if a == pair_a0 {
                        if fold.is_null() {
                            fold = unsafe { two_open_fold_inner(st_ptr, eb) }?;
                        }
                        let mut r0 = CTgvIo::default()
                            .integers(&[10])
                            .pointers(&[plan_at(pair_a0)]);
                        unsafe { two_call(TWO_OP_EXTPLAN, &mut r0, eb) }?;
                        let mut r1 = CTgvIo::default()
                            .integers(&[10])
                            .pointers(&[plan_at(pair_a1)]);
                        unsafe { two_call(TWO_OP_EXTPLAN, &mut r1, eb) }?;
                        unsafe {
                            let [left_id, ..] = r0.u;
                            let [right_id, ..] = r1.u;
                            sift_two_fold_add_dist_pieces(fold, left_id | right_id)
                        };
                    }
                    run_preagg = run_with_bail(fold, eb)?;
                    if !run_preagg {
                        fold = unsafe { sift_two_drop_fold(st_ptr) };
                    }
                } else if dec.mode == 2 {
                    if fold.is_null() {
                        fold = unsafe { two_open_fold_inner(st_ptr, eb) }?;
                    }
                    run_preagg = run_with_bail(fold, eb)?;
                    if !run_preagg && dec.defer {
                        fold = unsafe { sift_two_drop_fold(st_ptr) };
                    }
                } else if dec.mode == 3 {
                    let mut m3 = CTgvIo::default()
                        .integers(&[22])
                        .pointers(&[st_ptr, plan_at(a), scan_desc])
                        .flags(&[st.ndims == 1 && dk0 == TWO_DIM_SPINE_LEFT, dec.bail_no_cube]);
                    unsafe { two_call(TWO_OP_EXEC, &mut m3, eb) }?;
                    let [_, _, _, spec_ptr, fold_ptr, ..] = m3.p;
                    let outer_spec = spec_ptr.cast::<crate::abi::spec::CSiftAggSpec>();
                    let afold = fold_ptr.cast::<TwoFold>();
                    active_grp = unsafe { sift_two_fold_group(afold) };
                    if !multi {
                        fold = afold;
                        st.group = active_grp;
                    }
                    let used_scope = unsafe {
                        super::ops_exec::scope_level(
                            st_ptr,
                            estate,
                            ists[a as usize],
                            csss[a as usize],
                            outer_spec.cast(),
                            active_grp,
                            plan_at(a) as usize as u64,
                            hash as usize as u64,
                            list_nth_ptr(st.arms, a) as usize as u64,
                        )
                        .map_err(|e| crate::guard::write_error(eb, &e))
                    }?;
                    run_preagg = used_scope
                        || unsafe {
                            run_preagg_arm(
                                st_ptr,
                                estate,
                                subs[a as usize],
                                csss[a as usize],
                                ists[a as usize],
                                outer_spec,
                                plan_at(a),
                                hash,
                                afold,
                                dec.allow_bail,
                                eb,
                            )
                        }?;
                    if !run_preagg {
                        if !multi {
                            fold = ptr::null_mut();
                        }
                        st.group = ptr::null_mut();
                        unsafe {
                            super::ops::free_group(active_grp)
                                .map_err(|e| crate::guard::write_error(eb, &e))
                        }?;
                    }
                    if run_preagg && multi {
                        let folded_group = unsafe {
                            super::abi::output(|out| {
                                super::fold::sift_rs_two_fold_finish(afold, out, eb)
                            })
                        }?;
                        st.cells += unsafe { sift_two_fold_cells(afold) };
                        let idx = st.n_arm_groups as usize;
                        unsafe { *st.arm_groups.add(idx) = folded_group };
                        st.n_arm_groups += 1;
                    }
                    active_grp = ptr::null_mut();
                }
                if opened_arm >= 0 {
                    unsafe {
                        super::ops_exec::clear_star(ists[a as usize], run_preagg)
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
                        eligible = unsafe { pg_bms_del_member(eligible, pair_a1, eb)? };
                    }
                    let raises = unsafe {
                        super::ops_exec::projection_raises(arm)
                            .map_err(|e| crate::guard::write_error(eb, &e))
                    }?;
                    if (dec.defer || (multi && unsafe { pg_bms_is_member(a, shared_bailed) }))
                        && !raises
                    {
                        rem_arms = unsafe { pg_lappend(rem_arms, arm, eb) }?;
                        rem_ids = unsafe { pg_lappend_int(rem_ids, arm_id_of(a), eb) }?;
                        continue;
                    }
                    for &ob in order.iter().take(nord as usize).skip(oi + 1) {
                        if unsafe { pg_bms_is_member(ob, eligible) } {
                            unsafe {
                                super::ops_exec::detach_arm(ists[ob as usize])
                                    .map_err(|e| crate::guard::write_error(eb, &e))
                            }?;
                        }
                    }
                    if fold.is_null() {
                        fold = unsafe { two_open_fold_inner(st_ptr, eb) }?;
                    }
                    let nrem = list_len(rem_arms);
                    for ri in 0..nrem {
                        let pend = list_nth_ptr(rem_arms, ri);
                        unsafe {
                            super::abi::check(super::fold::sift_rs_two_fold_arm(
                                fold,
                                pend,
                                hash.cast(),
                                eb,
                            ))
                        }?;
                    }
                    unsafe { pg_list_free(rem_arms) };
                    unsafe { pg_list_free(rem_ids) };
                    rem_arms = ptr::null_mut();
                    rem_ids = ptr::null_mut();
                    unsafe {
                        super::abi::check(super::fold::sift_rs_two_fold_arm(
                            fold,
                            arm,
                            hash.cast(),
                            eb,
                        ))
                    }?;
                }
            }
            if !bailed {
                let nrem = list_len(rem_arms);
                let mut stream_fold: *mut TwoFold = ptr::null_mut();
                if nrem >= 2 {
                    let stream_group = unsafe {
                        super::ops_exec::run_stream(
                            st_ptr,
                            rem_arms,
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
                        fold = unsafe { two_open_fold_inner(st_ptr, eb) }?;
                    }
                    for ri in 0..nrem {
                        let arm = list_nth_ptr(rem_arms, ri);
                        unsafe {
                            super::abi::check(super::fold::sift_rs_two_fold_arm(
                                fold,
                                arm,
                                hash.cast(),
                                eb,
                            ))
                        }?;
                    }
                }
                st.group = unsafe { sift_two_fold_group(fold) };
                if !hash.is_null() && unsafe { sift_two_hash_left(hash) } {
                    unsafe { two_fold_unmatched(st_ptr, fold, hash, eb) }?;
                }
            }
        }
        Ok(())
    })();

    if !active_grp.is_null() && active_grp != st.group {
        let _ = unsafe {
            super::ops::free_group(active_grp)
                .map_err(|e| crate::guard::write_error(ptr::null_mut(), &e))
        };
    }
    if !hash.is_null() {
        unsafe { sift_two_hash_close(hash) };
    }
    if opened_arm >= 0 {
        let _ = unsafe {
            super::ops_exec::close_star(ists[opened_arm as usize])
                .map_err(|e| crate::guard::write_error(ptr::null_mut(), &e))
        };
    }
    unsafe { pg_list_free(rem_arms) };
    unsafe { pg_list_free(rem_ids) };
    run_res?;
    if bailed {
        return Ok(false);
    }
    *fold_out = fold;
    Ok(true)
}
