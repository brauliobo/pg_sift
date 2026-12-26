//! Rust preaggregate arm orchestration for Sift Two-Level Aggregate,
//! split from `two_exec_api.rs`.

use core::ffi::{c_int, c_void};
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};

use crate::agg::exec::two::abi::{
    CTwoStateTail, SIFT_AGG_MAX_KEYS, TWO_DIM_SPINE_LEFT, pg_bms_add_member, pg_bms_del_member,
    pg_bms_free, pg_bms_is_member, pg_bms_next_member, pg_bms_num_members, pg_expr_type_info,
    pg_lappend, pg_lappend_int, pg_list_free, pg_list_len, pg_list_nth, pg_list_nth_int,
    state_tail, two_call,
};
use crate::agg::exec::two::disjoint::two_find_per_gran_pair;
use crate::agg::exec::two::exec::{sift_two_drop_fold, two_open_fold_inner};
use crate::agg::exec::two::fold::{
    TwoFold, sift_two_fold_add_dist_pieces, sift_two_fold_cells, sift_two_fold_group,
};
use crate::agg::exec::two::hash::{
    CTwoHash, sift_two_hash_close, sift_two_hash_left, sift_two_hash_spilled,
    sift_two_hash_unique_keys,
};
use crate::agg::exec::two::join_plan::{two_fold_hashed, two_fold_unmatched, two_pair_rollup_ok};
use crate::agg::exec::two::plan_exports::{
    CTwoArmRunDecision, sift_rs_two_build_arm_order, sift_rs_two_key_in_all_sets,
    sift_rs_two_preagg_arm_state_ok, sift_rs_two_preagg_dims_ok, sift_rs_two_select_arm_mode,
};
use crate::c_host::sift_host_alloc;
use crate::tgv_host::{CTgvIo, TWO_OP_EXEC, TWO_OP_EXTPLAN, TWO_OP_NODE, TWO_OP_STATE_CSS};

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
    let mut io = CTgvIo::default();
    io.i[0] = 7; // unwrap arm SubqueryScanState/CustomScanState -> inspect SiftAggState flags
    io.p[0] = arm;
    unsafe { two_call(TWO_OP_EXTPLAN, &mut io, eb) }?;
    if !io.b[0] {
        return Ok(false);
    }
    let f = io.u[0];
    if !sift_rs_two_preagg_arm_state_ok(
        id_attno,
        (f & 1) != 0,
        (f & 2) != 0,
        (f & 4) != 0,
        (f & 8) != 0,
        (f & 16) != 0,
        (f & 32) != 0,
        io.i[1] as c_int,
        (f & 64) != 0,
        (f & 128) != 0,
        io.i[2],
        io.i[3] as c_int,
    ) {
        return Ok(false);
    }
    let mut pio = CTgvIo::default();
    pio.i[0] = 8; // check sources ops + sift_agg_two_ext_plan_f2 + dead_lookup + jexpr_cache
    pio.p[0] = st_ptr;
    pio.p[1] = estate;
    pio.p[2] = io.p[1]; // sub
    pio.p[3] = io.p[2]; // css
    pio.p[4] = spine_cell_keys;
    pio.p[5] = spine_join_keys;
    pio.u[0] = plan_ptr as usize as u64;
    pio.i[1] = i64::from(arm_idx);
    pio.i[2] = i64::from(id_attno);
    unsafe { two_call(TWO_OP_EXTPLAN, &mut pio, eb) }?;
    if !pio.b[0] {
        return Ok(false);
    }
    *sub_out = io.p[1];
    *css_out = io.p[2];
    *ist_out = io.p[2];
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
    let nin = unsafe { pg_list_len(st.inputs, eb) }?;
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
        let mut bio = CTgvIo::default();
        bio.i[0] = 14; // sift_agg_key_bin(spec, k) == NULL && spine_outer_expr_ok(e)
        bio.p[0] = st.spec.cast();
        bio.i[1] = i64::from(k);
        let e = unsafe { pg_list_nth(st.inputs, c_int::from(key.attno) - 1, eb) }?;
        bio.p[1] = e;
        unsafe { two_call(TWO_OP_NODE, &mut bio, eb) }?;
        if !bio.b[0] {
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
    let mut uio = CTgvIo::default();
    uio.i[0] = 18; // sift_two_hash_unique_for_exprs(hash, exprs, colls)
    uio.p[0] = hash.cast();
    uio.p[1] = exprs;
    uio.p[2] = colls.as_mut_ptr().cast();
    let res = unsafe { two_call(TWO_OP_EXEC, &mut uio, eb) };
    unsafe { pg_list_free(exprs) };
    res?;
    Ok(uio.b[0])
}

#[allow(clippy::too_many_arguments)]
unsafe fn run_preagg_arm(
    st_ptr: *mut c_void,
    estate: *mut c_void,
    sub: *mut c_void,
    css: *mut c_void,
    ist: *mut c_void,
    outer_spec: *const crate::agg::exec::abi::spec::CSiftAggSpec,
    plan: *const c_void,
    hash: *mut CTwoHash,
    fold: *mut TwoFold,
    allow_bail: bool,
    eb: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    let mut io = CTgvIo::default();
    io.i[0] = 19; // run_preagg_arm loop over ist->sources (PG_TRY around icx + drain_inner_group on fallback)
    io.p[0] = st_ptr;
    io.p[1] = estate;
    io.p[2] = sub;
    io.p[3] = css;
    io.p[4] = ist;
    io.p[5] = outer_spec.cast_mut().cast();
    io.u[0] = plan as usize as u64;
    io.u[1] = hash as usize as u64;
    io.u[2] = fold as usize as u64;
    io.b[0] = allow_bail;
    unsafe { two_call(TWO_OP_EXEC, &mut io, eb) }?;
    Ok(io.b[1])
}

pub(crate) unsafe fn two_run_preagg(
    st_ptr: *mut c_void,
    estate: *mut c_void,
    fold_out: &mut *mut TwoFold,
    eb: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    let st = unsafe { state_tail(st_ptr) };
    let narms = unsafe { pg_list_len(st.arms, eb) }?;
    if narms < 1 {
        return Ok(false);
    }
    let multi = narms > 1;
    let mut spine_cell_keys: *mut c_void = ptr::null_mut();
    let mut spine_join_keys: *mut c_void = ptr::null_mut();
    let dm0 = if st.ndims == 1 {
        unsafe { pg_list_nth(st.dims, 0, eb) }?
    } else {
        ptr::null_mut()
    };
    let has_mq = if !dm0.is_null() {
        let ops = unsafe { pg_list_nth(dm0, 3, eb) }?;
        !unsafe { pg_list_nth(ops, 3, eb) }?.is_null()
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
        spine_cell_keys = unsafe { pg_list_nth(dm0, 1, eb) }?;
        spine_join_keys = unsafe { pg_list_nth(dm0, 2, eb) }?;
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
    let mut sz_io = CTgvIo::default();
    sz_io.i[0] = 9; // sizeof(SiftTwoExtPlan)
    unsafe { two_call(TWO_OP_EXTPLAN, &mut sz_io, eb) }?;
    let plan_sz = sz_io.u[0] as usize;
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
    let arm_id_of = |a: c_int, eb_i: *mut SiftErrBuf| -> Result<c_int, SiftStatus> {
        let len = unsafe { pg_list_len(arm_id_attnos, eb_i) }?;
        if a >= 0 && a < len {
            unsafe { pg_list_nth_int(arm_id_attnos, a, eb_i) }
        } else {
            Ok(0)
        }
    };
    let mut eligible: *mut c_void = ptr::null_mut();
    for a in 0..narms {
        let arm_disjoint = !multi || unsafe { pg_bms_is_member(a, st.disjoint_arms) };
        let raw_id = if !multi {
            st.id_attno
        } else {
            arm_id_of(a, eb)?
        };
        let id_att = if arm_disjoint || candidate_pair {
            raw_id
        } else {
            0
        };
        let arm = unsafe { pg_list_nth(st.arms, a, eb) }?;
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
        let arm = unsafe { pg_list_nth(st_arms, a, eb_i) }?;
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
        let mut rio = CTgvIo::default();
        rio.i[0] = 10; // read plan->base.rewrite_dist_id
        rio.p[0] = plan_at(a);
        unsafe { two_call(TWO_OP_EXTPLAN, &mut rio, eb_i) }?;
        Ok(rio.u[0] == 0)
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
                let mut rio = CTgvIo::default();
                rio.i[0] = 10;
                rio.p[0] = plan_at(a);
                unsafe { two_call(TWO_OP_EXTPLAN, &mut rio, eb) }?;
                if rio.u[0] == 0 {
                    continue;
                }
                if !replan_no_dist(a, &mut subs, &mut csss, &mut ists, eb)? {
                    eligible = unsafe { pg_bms_del_member(eligible, a) };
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

    let mut cio = CTgvIo::default();
    cio.i[0] = 0; // css.custom_ps, scan_desc
    cio.p[0] = st_ptr;
    unsafe { two_call(TWO_OP_STATE_CSS, &mut cio, eb) }?;
    let custom_ps = cio.p[1];
    let scan_desc = cio.p[2];

    let run_res = (|| -> Result<(), SiftStatus> {
        if st.ndims == 1 {
            let mut hio = CTgvIo::default();
            hio.i[0] = 11; // sift_two_hash_new
            hio.p[0] = dm0;
            hio.p[1] = unsafe { pg_list_nth(custom_ps, 0, eb) }?;
            hio.p[2] = st.hash_cx;
            hio.p[3] = st.gcx.cast();
            hio.b[0] = true;
            unsafe { two_call(TWO_OP_EXEC, &mut hio, eb) }?;
            hash = hio.p[4].cast::<CTwoHash>();
            if unsafe { sift_two_hash_spilled(hash) } {
                eligible = ptr::null_mut();
                has_pair = false;
            } else {
                let unique_spine = unsafe { two_spine_unique_for_outer(st, hash, eb) }?;
                if !unique_spine {
                    for a in 0..narms {
                        if unsafe { pg_bms_is_member(a, eligible) } {
                            let mut rio = CTgvIo::default();
                            rio.i[0] = 10;
                            rio.p[0] = plan_at(a);
                            unsafe { two_call(TWO_OP_EXTPLAN, &mut rio, eb) }?;
                            if rio.u[0] != 0
                                && !replan_no_dist(a, &mut subs, &mut csss, &mut ists, eb)?
                            {
                                eligible = unsafe { pg_bms_del_member(eligible, a) };
                            }
                        }
                    }
                }
                if has_pair
                    && (!unsafe { pg_bms_is_member(pair_a0, eligible) }
                        || !unsafe { pg_bms_is_member(pair_a1, eligible) })
                {
                    eligible =
                        unsafe { pg_bms_del_member(pg_bms_del_member(eligible, pair_a0), pair_a1) };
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
                let mut pio = CTgvIo::default();
                pio.i[0] = 11; // wire pair_ok_grans / pair_check_grans / pair_disjoint_ecol / pair_rollup_ok
                pio.p[0] = ists[pair_a0 as usize];
                pio.p[1] = plan_at(pair_a0);
                pio.p[2] = plan_at(pair_a1);
                pio.p[3] = st.gcx.cast();
                pio.i[1] = i64::from(pair_sub_ecol);
                pio.b[0] = rok;
                unsafe { two_call(TWO_OP_EXTPLAN, &mut pio, eb) }?;
            }
            if !multi || unsafe { pg_bms_num_members(eligible) } >= 2 {
                let mut coh = CTgvIo::default();
                coh.i[0] = 20; // sift_two_run_preagg_cohorts
                coh.p[0] = st_ptr;
                coh.p[1] = estate;
                coh.p[2] = order.as_ptr().cast_mut().cast();
                coh.p[3] = eligible;
                coh.p[4] = subs.as_mut_ptr().cast();
                coh.p[5] = csss.as_mut_ptr().cast();
                coh.u[0] = ists.as_mut_ptr() as usize as u64;
                coh.u[1] = plans_raw as usize as u64;
                coh.u[2] = hash as usize as u64;
                coh.u[3] = (&raw mut fold) as usize as u64;
                coh.u[4] = (&raw mut shared_done) as usize as u64;
                coh.u[5] = (&raw mut shared_bailed) as usize as u64;
                coh.i[1] = i64::from(nord);
                coh.i[2] = i64::from(narms);
                coh.i[3] = i64::from(pair_a0);
                coh.i[4] = i64::from(pair_a1);
                coh.b[0] = has_pair;
                unsafe { two_call(TWO_OP_EXEC, &mut coh, eb) }?;
                if !multi && !coh.b[1] {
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
                    let arm = unsafe { pg_list_nth(st.arms, a, eb) }?;
                    let mut cio2 = CTgvIo::default();
                    cio2.i[0] = 21; // !projection_raises && stream_can_add
                    cio2.p[0] = rem_arms;
                    cio2.p[1] = rem_ids;
                    cio2.p[2] = arm;
                    cio2.p[3] = st.gcx.cast();
                    cio2.i[1] = i64::from(arm_id_of(a, eb)?);
                    unsafe { two_call(TWO_OP_EXEC, &mut cio2, eb) }?;
                    if cio2.b[0] {
                        run_preagg = false;
                    }
                }
                let mut bio = CTgvIo::default();
                bio.i[0] = 12; // set plan->data_bailed, star_open, bind_plan_hash
                bio.p[0] = st_ptr;
                bio.p[1] = ists[a as usize];
                bio.p[2] = plan_at(a);
                bio.p[3] = (&raw mut data_bailed).cast();
                bio.p[4] = hash.cast();
                bio.i[1] = i64::from(a);
                bio.b[0] = run_preagg;
                unsafe { two_call(TWO_OP_EXTPLAN, &mut bio, eb) }?;
                if run_preagg {
                    opened_arm = a;
                    run_preagg = bio.b[1];
                }
                if !run_preagg {
                    dec.mode = 0;
                }
                let run_with_bail =
                    |f: *mut TwoFold, eb_in: *mut SiftErrBuf| -> Result<bool, SiftStatus> {
                        let mut bnc = CTgvIo::default();
                        bnc.i[0] = 13;
                        bnc.p[0] = plan_at(a);
                        bnc.b[0] = dec.bail_no_cube;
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
                        let mut r0 = CTgvIo::default();
                        r0.i[0] = 10;
                        r0.p[0] = plan_at(pair_a0);
                        unsafe { two_call(TWO_OP_EXTPLAN, &mut r0, eb) }?;
                        let mut r1 = CTgvIo::default();
                        r1.i[0] = 10;
                        r1.p[0] = plan_at(pair_a1);
                        unsafe { two_call(TWO_OP_EXTPLAN, &mut r1, eb) }?;
                        unsafe { sift_two_fold_add_dist_pieces(fold, r0.u[0] | r1.u[0]) };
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
                    let mut m3 = CTgvIo::default();
                    m3.i[0] = 22; // outer_spec + afold + set bail_no_cube
                    m3.p[0] = st_ptr;
                    m3.p[1] = plan_at(a);
                    m3.p[2] = scan_desc;
                    m3.b[0] = st.ndims == 1 && dk0 == TWO_DIM_SPINE_LEFT;
                    m3.b[1] = dec.bail_no_cube;
                    unsafe { two_call(TWO_OP_EXEC, &mut m3, eb) }?;
                    let outer_spec = m3.p[3].cast::<crate::agg::exec::abi::spec::CSiftAggSpec>();
                    let afold = m3.p[4].cast::<TwoFold>();
                    active_grp = unsafe { sift_two_fold_group(afold) };
                    if !multi {
                        fold = afold;
                        st.group = active_grp;
                    }
                    let mut sc = CTgvIo::default();
                    sc.i[0] = 23; // two_try_scope
                    sc.p[0] = st_ptr;
                    sc.p[1] = estate;
                    sc.p[2] = ists[a as usize];
                    sc.p[3] = csss[a as usize];
                    sc.p[4] = outer_spec.cast();
                    sc.p[5] = active_grp;
                    sc.u[0] = plan_at(a) as usize as u64;
                    sc.u[1] = hash as usize as u64;
                    sc.u[2] = unsafe { pg_list_nth(st.arms, a, eb) }? as usize as u64;
                    unsafe { two_call(TWO_OP_EXEC, &mut sc, eb) }?;
                    run_preagg = sc.b[0]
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
                        let mut fio = CTgvIo::default();
                        fio.i[0] = 15;
                        fio.p[0] = active_grp;
                        unsafe { two_call(TWO_OP_EXEC, &mut fio, eb) }?;
                    }
                    if run_preagg && multi {
                        let mut fin = CTgvIo::default();
                        fin.i[0] = 14;
                        fin.p[0] = afold.cast();
                        unsafe { two_call(TWO_OP_EXEC, &mut fin, eb) }?;
                        st.cells += unsafe { sift_two_fold_cells(afold) };
                        let idx = st.n_arm_groups as usize;
                        unsafe { *st.arm_groups.add(idx) = fin.p[1] };
                        st.n_arm_groups += 1;
                    }
                    active_grp = ptr::null_mut();
                }
                if opened_arm >= 0 {
                    let mut clo = CTgvIo::default();
                    clo.i[0] = 14; // clear_star if !run_preagg + star_close if run_preagg || !star_preopened
                    clo.p[0] = ists[a as usize];
                    clo.b[0] = run_preagg;
                    unsafe { two_call(TWO_OP_EXTPLAN, &mut clo, eb) }?;
                    opened_arm = -1;
                }
                if !run_preagg {
                    let arm = unsafe { pg_list_nth(st.arms, a, eb) }?;
                    if !multi && hash.is_null() {
                        bailed = true;
                        break;
                    }
                    if has_pair && a == pair_a0 {
                        eligible = unsafe { pg_bms_del_member(eligible, pair_a1) };
                    }
                    let mut pr = CTgvIo::default();
                    pr.i[0] = 24; // sift_two_fold_arm_projection_raises(arm)
                    pr.p[0] = arm;
                    unsafe { two_call(TWO_OP_EXEC, &mut pr, eb) }?;
                    if (dec.defer || (multi && unsafe { pg_bms_is_member(a, shared_bailed) }))
                        && !pr.b[0]
                    {
                        rem_arms = unsafe { pg_lappend(rem_arms, arm, eb) }?;
                        rem_ids = unsafe { pg_lappend_int(rem_ids, arm_id_of(a, eb)?, eb) }?;
                        continue;
                    }
                    for &ob in order.iter().take(nord as usize).skip(oi + 1) {
                        if unsafe { pg_bms_is_member(ob, eligible) } {
                            let mut det = CTgvIo::default();
                            det.i[0] = 25; // sift_agg_fuse_detach(&ists[ob]->arm)
                            det.p[0] = ists[ob as usize];
                            unsafe { two_call(TWO_OP_EXEC, &mut det, eb) }?;
                        }
                    }
                    if fold.is_null() {
                        fold = unsafe { two_open_fold_inner(st_ptr, eb) }?;
                    }
                    let nrem = unsafe { pg_list_len(rem_arms, eb) }?;
                    for ri in 0..nrem {
                        let pend = unsafe { pg_list_nth(rem_arms, ri, eb) }?;
                        let mut fa = CTgvIo::default();
                        fa.i[0] = 26; // sift_two_fold_arm(fold, pend, hash)
                        fa.p[0] = fold.cast();
                        fa.p[1] = pend;
                        fa.p[2] = hash.cast();
                        unsafe { two_call(TWO_OP_EXEC, &mut fa, eb) }?;
                    }
                    unsafe { pg_list_free(rem_arms) };
                    unsafe { pg_list_free(rem_ids) };
                    rem_arms = ptr::null_mut();
                    rem_ids = ptr::null_mut();
                    let mut fa = CTgvIo::default();
                    fa.i[0] = 26;
                    fa.p[0] = fold.cast();
                    fa.p[1] = arm;
                    fa.p[2] = hash.cast();
                    unsafe { two_call(TWO_OP_EXEC, &mut fa, eb) }?;
                }
            }
            if !bailed {
                let nrem = unsafe { pg_list_len(rem_arms, eb) }?;
                let mut stream_fold: *mut TwoFold = ptr::null_mut();
                if nrem >= 2 {
                    let mut sio = CTgvIo::default();
                    sio.i[0] = 27; // sift_two_stream / sift_two_stream_cov
                    sio.p[0] = st_ptr;
                    sio.p[1] = rem_arms;
                    sio.p[2] = rem_ids;
                    sio.p[3] = if !hash.is_null() {
                        dm0
                    } else {
                        ptr::null_mut()
                    };
                    sio.p[4] = hash.cast();
                    sio.p[5] = fold.cast();
                    unsafe { two_call(TWO_OP_EXEC, &mut sio, eb) }?;
                    stream_fold = sio.p[0].cast::<TwoFold>();
                }
                if !stream_fold.is_null() {
                    fold = stream_fold;
                } else {
                    if fold.is_null() {
                        fold = unsafe { two_open_fold_inner(st_ptr, eb) }?;
                    }
                    for ri in 0..nrem {
                        let arm = unsafe { pg_list_nth(rem_arms, ri, eb) }?;
                        let mut fa = CTgvIo::default();
                        fa.i[0] = 26;
                        fa.p[0] = fold.cast();
                        fa.p[1] = arm;
                        fa.p[2] = hash.cast();
                        unsafe { two_call(TWO_OP_EXEC, &mut fa, eb) }?;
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
        let mut fio = CTgvIo::default();
        fio.i[0] = 15;
        fio.p[0] = active_grp;
        let _ = unsafe { two_call(TWO_OP_EXEC, &mut fio, ptr::null_mut()) };
    }
    if !hash.is_null() {
        unsafe { sift_two_hash_close(hash) };
    }
    if opened_arm >= 0 {
        let mut clo = CTgvIo::default();
        clo.i[0] = 15; // star_close unconditionally
        clo.p[0] = ists[opened_arm as usize];
        let _ = unsafe { two_call(TWO_OP_EXTPLAN, &mut clo, ptr::null_mut()) };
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
