//! Public `two_stream` coverage and arm-compatibility entrypoints (`can_add`, `cov`).

use core::ffi::{c_int, c_void};
use core::ptr;

use sift_abi::{HostMemCtx, PgExprContext, PgList, SiftErrBuf, SiftStatus};

use crate::f2::scope::unnest::run::abi::*;
use crate::f2::scope::unnest::two::outer::SIFT_AGG_MAX_KEYS;
use crate::f2::scope::unnest::two_plan::bind::two_stream_bind_inner;
use crate::f2::scope::unnest::two_plan::{
    STREAM_MAX_AGGS, StreamArm, StreamPlan, sift_agg_fuse_detach, sift_agg_group_free,
    sift_agg_scope_routers_equal, sift_agg_star_close, stream_rank, t_pg_fold_direct_inputs,
    t_pg_fold_new, t_pg_node_natts, t_pg_slot_ops, t_pg_spine_rescan, t_pg_star_open_route,
    two_stream_arm_inner, two_stream_match_inner,
};
use crate::host::sift_rs_two_fold_arm;
use crate::host::sift_rs_two_fold_values;
use crate::host::sift_rs_two_hash_new;
use crate::host::sift_two_fold_group as sift_rs_two_fold_group;
use crate::host::sift_two_hash_close;
use crate::host::sift_two_hash_left;
use crate::host::sift_two_hash_spilled;
use crate::host::sift_two_hash_unmatched;

unsafe fn spine_supported(dim: *mut c_void, nout: c_int, keys_out: &mut *mut c_void) -> bool {
    let (keys, ops) = unsafe {
        (
            sift_r3_pg_list_nth(dim.cast(), 1),
            sift_r3_pg_list_nth(dim.cast(), 3),
        )
    };
    *keys_out = keys;
    if !unsafe { sift_r3_pg_list_nth(ops.cast(), 3) }.is_null() {
        return false;
    }
    let nk = unsafe { sift_r3_pg_list_len(keys.cast()) };
    for i in 0..nk {
        let n = unsafe { sift_r3_pg_list_nth(keys.cast(), i) };
        let mut ni = CUNodeInfo::default();
        unsafe { u_pg_node_unpack(n, false, &mut ni) };
        if ni.kind != UN_NODE_VAR || ni.i2 <= 0 || ni.i2 > nout {
            return false;
        }
    }
    true
}

unsafe fn close_stars(opened: &mut [*mut c_void; 32]) {
    for star in opened.iter_mut().filter(|s| !s.is_null()) {
        unsafe { sift_agg_star_close(core::mem::replace(star, ptr::null_mut())) };
    }
}

pub(crate) unsafe fn ts_can_add_inner(
    arms: *mut PgList,
    id_attnos: *mut PgList,
    cand: *mut c_void,
    cand_id: i32,
    cx: *mut HostMemCtx,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        *ok_out = false;
        let n = if arms.is_null() {
            0
        } else {
            sift_r3_pg_list_len(arms)
        };
        let (mut wm, mut hm, mut exact_f) = (0, 0, false);
        u_pg_globals(&mut wm, &mut hm, &mut exact_f);
        if n < 1
            || n >= 32
            || sift_r3_pg_list_len(id_attnos) != n
            || cand.is_null()
            || cand_id <= 0
            || exact_f
        {
            return SiftStatus::Ok;
        }
        let a0 = sift_r3_pg_list_nth(arms, 0);
        let natts = t_pg_node_natts(a0, ptr::null_mut());
        if natts > (SIFT_AGG_MAX_KEYS + STREAM_MAX_AGGS) as c_int
            || t_pg_node_natts(cand, ptr::null_mut()) != natts
        {
            return SiftStatus::Ok;
        }
        let pcx = sift_f2agg_mcxt_create(cx, c"sift two stream probe".as_ptr(), err);
        if pcx.is_null() {
            return status_from_err(err);
        }
        let old = u_pg_mcxt_ctx(pcx, 2);
        let mut plan = StreamPlan::new(ptr::null(), natts as usize, false);
        plan.arms = vec![StreamArm::default(); (n + 1) as usize];
        let mut st = SiftStatus::Ok;
        let mut ok = true;
        for a in 0..(n as usize) {
            let node = sift_r3_pg_list_nth(arms, a as c_int);
            let id_att = u_pg_list_nth_int(id_attnos, a as c_int);
            let mut aok = false;
            st = two_stream_arm_inner(&mut plan.arms[a], node, id_att, natts, &mut aok, err);
            if st != SiftStatus::Ok || !aok {
                ok = false;
                break;
            }
            if a == 0
                || stream_rank(&*(*plan.arms[a].state).spec)
                    > stream_rank(&*(*plan.arms[plan.base_idx].state).spec)
            {
                plan.base_idx = a;
            }
        }
        if st == SiftStatus::Ok && ok {
            let mut cok = false;
            st = two_stream_arm_inner(
                &mut plan.arms[n as usize],
                cand,
                cand_id,
                natts,
                &mut cok,
                err,
            );
            if st == SiftStatus::Ok && cok {
                if stream_rank(&*(*plan.arms[n as usize].state).spec)
                    > stream_rank(&*(*plan.arms[plan.base_idx].state).spec)
                {
                    plan.base_idx = n as usize;
                }
                ok = two_stream_match_inner(&mut plan) && plan.arms.len() == (n + 1) as usize;
            } else {
                ok = false;
            }
        }

        u_pg_mcxt_ctx(old, 2);
        MemoryContextDelete(pcx);
        *ok_out = st == SiftStatus::Ok && ok;

        st
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn ts_cov_inner(
    spec: *const c_void,
    inputs: *mut c_void,
    arms: *mut PgList,
    id_attnos: *mut PgList,
    dim: *mut c_void,
    spine: *mut c_void,
    fold_cx: *mut PgExprContext,
    hash_cx: *mut PgExprContext,
    cx: *mut HostMemCtx,
    desc: *mut c_void,
    shared_hash: *mut c_void,
    existing_fold: *mut c_void,
    cov: *const c_void,
    streamed: *mut i32,
    scan_fn: unsafe extern "C" fn(
        *const c_void,
        *mut c_void,
        *const c_void,
        *mut c_void,
        *mut c_void,
        *const PgList,
        *const c_void,
        bool,
        *mut HostMemCtx,
        *mut bool,
        *mut SiftErrBuf,
    ) -> SiftStatus,
    fold_out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        *fold_out = ptr::null_mut();
        let n = if arms.is_null() {
            0
        } else {
            sift_r3_pg_list_len(arms)
        };
        let min_arms = if !cov.is_null() { 1 } else { 2 };
        let (mut wm, mut hm, mut exact_f) = (0, 0, false);
        u_pg_globals(&mut wm, &mut hm, &mut exact_f);
        if n < min_arms || n > 32 || sift_r3_pg_list_len(id_attnos) != n || exact_f {
            return SiftStatus::Ok;
        }
        let a0 = sift_r3_pg_list_nth(arms, 0);
        let mut ad = ptr::null_mut();
        let natts = t_pg_node_natts(a0, &mut ad);
        let mut spine_keys = ptr::null_mut();
        if natts > (SIFT_AGG_MAX_KEYS + STREAM_MAX_AGGS) as c_int
            || (!dim.is_null() && !spine_supported(dim, natts, &mut spine_keys))
        {
            return SiftStatus::Ok;
        }
        let pcx = sift_f2agg_mcxt_create(cx, c"sift two streaming".as_ptr(), err);
        if pcx.is_null() {
            return status_from_err(err);
        }
        let old = u_pg_mcxt_ctx(pcx, 2);
        let mut plan = StreamPlan::new(spec.cast(), natts as usize, !cov.is_null());
        plan.arms = vec![StreamArm::default(); n as usize];
        let mut st = SiftStatus::Ok;
        for a in 0..(n as usize) {
            let node = sift_r3_pg_list_nth(arms, a as c_int);
            let id_att = u_pg_list_nth_int(id_attnos, a as c_int);
            let mut aok = false;
            st = two_stream_arm_inner(&mut plan.arms[a], node, id_att, natts, &mut aok, err);
            if st != SiftStatus::Ok {
                break;
            }
            if !aok {
                plan.arms.truncate(a);
                break;
            }
            if a == 0
                || stream_rank(&*(*plan.arms[a].state).spec)
                    > stream_rank(&*(*plan.arms[plan.base_idx].state).spec)
            {
                plan.base_idx = a;
            }
        }
        let mut d_inputs = ptr::null_mut();
        let mut ok = false;
        let mut opened = [ptr::null_mut(); 32];
        let mut hash = shared_hash;
        let mut probe: *mut c_void = ptr::null_mut();
        let mut fold = existing_fold;
        if st == SiftStatus::Ok
            && (plan.arms.len() as i32) >= min_arms
            && two_stream_match_inner(&mut plan)
            && (cov.is_null() || plan.arms.len() == n as usize)
        {
            st = t_pg_fold_direct_inputs(inputs, natts, &mut d_inputs, err);
            if st == SiftStatus::Ok && !d_inputs.is_null() {
                let bi = plan.base_idx;
                let b_ast = plan.arms[bi].state;
                if !(*b_ast).star.is_null() {
                    opened[bi] = (*b_ast).star;
                    let mut rok = false;
                    st = t_pg_star_open_route(b_ast, &mut rok, err);
                    if st == SiftStatus::Ok && !rok {
                        plan.arms.clear();
                    }
                }
                if st == SiftStatus::Ok {
                    let mut a = 0usize;
                    while a < plan.arms.len() {
                        let ast = plan.arms[a].state;
                        if a != bi && !(*ast).star.is_null() {
                            opened[a] = (*ast).star;
                            let mut rok = false;
                            st = t_pg_star_open_route(ast, &mut rok, err);
                            if st != SiftStatus::Ok {
                                break;
                            }
                            if !rok
                                || !sift_agg_scope_routers_equal((*b_ast).sources, (*ast).sources)
                            {
                                plan.arms.truncate(a);
                                break;
                            }
                        }
                        a += 1;
                    }
                }
                let mut bind_ok = false;
                if st == SiftStatus::Ok
                    && (plan.arms.len() as i32) >= min_arms
                    && (cov.is_null() || plan.arms.len() == n as usize)
                    && plan.base_idx < plan.arms.len()
                {
                    st = two_stream_bind_inner(&mut plan, &mut bind_ok, err);
                }
                if st == SiftStatus::Ok && bind_ok {
                    if hash.is_null() && !spine.is_null() {
                        let mut h_out = ptr::null_mut();
                        st = sift_rs_two_hash_new(dim, spine, hash_cx, pcx, true, &mut h_out, err);
                        hash = h_out.cast();
                    }
                    if st == SiftStatus::Ok && !hash.is_null() {
                        st = t_pg_slot_ops(
                            ad,
                            ptr::null_mut(),
                            3,
                            &mut probe,
                            ptr::null_mut(),
                            ptr::null_mut(),
                            err,
                        );
                    }
                    if st == SiftStatus::Ok
                        && (hash.is_null() || !sift_two_hash_spilled(hash.cast()))
                    {
                        if fold.is_null() {
                            st = t_pg_fold_new(
                                spec.cast(),
                                inputs,
                                fold_cx.cast(),
                                pcx,
                                desc,
                                &mut fold,
                                err,
                            );
                        }
                        if st == SiftStatus::Ok {
                            let mut scan_ok = false;
                            let complete = existing_fold.is_null() && plan.arms.len() == n as usize;
                            st = scan_fn(
                                (&raw const plan).cast(),
                                fold,
                                d_inputs,
                                hash,
                                probe,
                                spine_keys.cast(),
                                cov,
                                complete,
                                pcx,
                                &mut scan_ok,
                                err,
                            );
                            if st == SiftStatus::Ok && scan_ok {
                                close_stars(&mut opened);
                                for arm in &plan.arms {
                                    sift_agg_fuse_detach((*arm.state).arm.as_mut_ptr().cast());
                                }
                                for a in plan.arms.len()..(n as usize) {
                                    let node = sift_r3_pg_list_nth(arms, a as c_int);
                                    st = sift_rs_two_fold_arm(fold.cast(), node, hash, err);
                                    if st != SiftStatus::Ok {
                                        break;
                                    }
                                }
                                if st == SiftStatus::Ok
                                    && shared_hash.is_null()
                                    && !hash.is_null()
                                    && sift_two_hash_left(hash.cast())
                                {
                                    loop {
                                        let sp = sift_two_hash_unmatched(hash.cast());
                                        if sp.is_null() {
                                            break;
                                        }
                                        st = sift_rs_two_fold_values(
                                            fold.cast(),
                                            d_inputs.cast(),
                                            ptr::null(),
                                            ptr::null(),
                                            sp,
                                            err,
                                        );
                                        if st != SiftStatus::Ok {
                                            break;
                                        }
                                    }
                                }
                                if st == SiftStatus::Ok {
                                    ok = true;
                                }
                            }
                        }
                    }
                }
            }
        }
        if shared_hash.is_null() && !hash.is_null() {
            sift_two_hash_close(hash.cast());
        }
        if !probe.is_null() {
            let mut mk = ptr::null_mut();
            let _ = t_pg_slot_ops(
                ptr::null_mut(),
                probe,
                2,
                &mut mk,
                ptr::null_mut(),
                ptr::null_mut(),
                err,
            );
        }
        close_stars(&mut opened);
        if !ok && existing_fold.is_null() && !fold.is_null() {
            let grp = sift_rs_two_fold_group(fold.cast());
            sift_agg_group_free(grp);
        }
        if st == SiftStatus::Ok && !ok && shared_hash.is_null() && !hash.is_null() {
            st = t_pg_spine_rescan(spine, err);
        }
        if ok {
            *streamed = plan.arms.len() as i32;
        }
        u_pg_mcxt_ctx(old, 2);
        if !ok {
            MemoryContextDelete(pcx);
        }
        *fold_out = if ok { fold } else { ptr::null_mut() };
        st
    }
}
