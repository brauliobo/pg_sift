use crate::f2::scope::unnest::run::abi::*;
use crate::f2::scope::unnest::stream::{covered::StreamCoverage, outer_shape::SpineTable, scan::StreamScan};
use crate::f2::scope::unnest::two_plan::bind::two_stream_bind_inner;
use crate::f2::scope::unnest::two_plan::{
    StreamArm, StreamPlan, new_probe, sift_agg_fuse_detach, sift_agg_group_free, sift_agg_scope_routers_equal,
    sift_agg_star_close, stream_rank, t_pg_fold_direct_inputs, t_pg_fold_new, t_pg_node_natts, t_pg_spine_rescan,
    t_pg_star_open_route, two_stream_arm_inner, two_stream_match_inner,
};
use crate::host::{
    sift_rs_two_fold_arm, sift_rs_two_fold_values, sift_rs_two_hash_new, sift_two_fold_group as sift_rs_two_fold_group,
    sift_two_hash_close, sift_two_hash_left, sift_two_hash_spilled, sift_two_hash_unmatched,
};
use crate::scope::leaf::{opt_mut_raw, opt_raw};
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::PgNode;
use sift_abi::{HostMemCtx, PgExprContext, PgList};
use sift_f2_agg::unnest::stream::{MAX_AGGS, MAX_KEYS};
use sift_host::SiftError;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::pg::ast::list_iter_ptr;
use sift_pg_base::pg::borrow::PgRefOpt as _;
unsafe fn spine_supported(dim: *mut c_void, nout: c_int, keys_out: &mut *mut c_void) -> bool {
    unsafe {
        let (keys, ops) = (
            sift_r3_pg_list_nth(dim.cast::<PgList>().as_ref(), 1).as_ptr(),
            sift_r3_pg_list_nth(dim.cast::<PgList>().as_ref(), 3).as_ptr(),
        );
        *keys_out = keys;
        if !sift_r3_pg_list_nth(ops.cast::<PgList>().as_ref(), 3).as_ptr().is_null() {
            return false;
        }
        for n in list_iter_ptr::<c_void>(keys.cast()) {
            let mut ni = CUNodeInfo::default();
            u_pg_node_unpack(n.cast::<PgNode>().as_ref(), false, &mut ni);
            if ni.kind != UN_NODE_VAR || ni.i2 <= 0 || ni.i2 > nout {
                return false;
            }
        }
        true
    }
}
fn close_stars(opened: &mut [*mut c_void; 32]) {
    for star in opened.iter_mut().filter(|s| !s.is_null()) {
        unsafe { sift_agg_star_close(&mut *core::mem::replace(star, ptr::null_mut()).cast()) };
    }
}
crate::scope::leaf::pg_safe_fns! {
pub(crate) fn ts_can_add_inner(
    arms: Option<&PgList>,
    id_attnos: Option<&PgList>,
    cand: Option<&sift_pg_base::sys::pg::PlanState>,
    cand_id: i32,
    cx: Option<&HostMemCtx>,
    ok_out: &mut bool,
) -> Result<(), SiftError> {
    let (arms, id_attnos, cand, cx): (*mut PgList, *mut PgList, *mut c_void, *mut HostMemCtx) =
        (opt_raw(arms), opt_raw(id_attnos), opt_raw(cand), opt_raw(cx));
    {
        *ok_out = false;
        let n = if arms.is_null() { 0 } else { sift_r3_pg_list_len(arms.as_ref()) };
        let (mut wm, mut hm, mut exact_f) = (0, 0, false);
        u_pg_globals(&mut wm, &mut hm, &mut exact_f);
        if n < 1 || n >= 32 || sift_r3_pg_list_len(id_attnos.as_ref()) != n || cand.is_null() || cand_id <= 0 || exact_f
        {
            return Ok(());
        }
        let a0 = sift_r3_pg_list_nth(arms.as_ref(), 0).as_ptr();
        let natts = t_pg_node_natts(&*a0.cast(), None);
        if natts > (MAX_KEYS + MAX_AGGS) as i32 || t_pg_node_natts(&*cand.cast(), None) != natts {
            return Ok(());
        }
        let pcx = u_pg_mcxt_create_rs(cx, c"sift two stream probe")?;
        let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(pcx);
        let res = (|| -> Result<bool, SiftError> {
            let mut plan = StreamPlan::new(ptr::null(), natts as usize, false);
            plan.arms = vec![StreamArm::default(); (n + 1) as usize];
            for (a, (node, id_att)) in list_iter_ptr::<c_void>(arms.cast())
                .zip(sift_pg_base::pg::ast::list_iter_int(id_attnos.cast()))
                .enumerate()
            {
                let mut aok = false;
                two_stream_arm_inner(&mut plan.arms[a], &*node.cast(), id_att, natts, &mut aok)?;
                if !aok {
                    return Ok(false);
                }
                let arm_spec = &*(&*plan.arms[a].state).spec;
                let base_spec = &*(&*plan.arms[plan.base_idx].state).spec;
                if a == 0 || stream_rank(arm_spec) > stream_rank(base_spec) {
                    plan.base_idx = a;
                }
            }
            let mut cok = false;
            two_stream_arm_inner(&mut plan.arms[n as usize], &*cand.cast(), cand_id, natts, &mut cok)?;
            if !cok {
                return Ok(false);
            }
            let cand_spec = &*(&*plan.arms[n as usize].state).spec;
            let base_spec = &*(&*plan.arms[plan.base_idx].state).spec;
            if stream_rank(cand_spec) > stream_rank(base_spec) {
                plan.base_idx = n as usize;
            }
            Ok(two_stream_match_inner(&mut plan) && plan.arms.len() == (n + 1) as usize)
        })();
        drop(_mcxt);
        MemoryContextDelete(pcx);
        *ok_out = res?;
        Ok(())
    }
}
}
pub(crate) fn ts_cov_inner(
    spec: Option<&sift_abi::handles::SiftAggSpec>,
    inputs: Option<&PgList>,
    arms: Option<&PgList>,
    id_attnos: Option<&PgList>,
    dim: Option<&PgList>,
    spine: Option<&sift_pg_base::sys::pg::PlanState>,
    fold_cx: &PgExprContext,
    hash_cx: Option<&PgExprContext>,
    cx: Option<&HostMemCtx>,
    desc: Option<&sift_abi::PgTupleDesc>,
    shared_hash: Option<&mut sift_abi::handles::TwoHash>,
    existing_fold: Option<&mut sift_abi::handles::TwoFold>,
    cov: Option<&sift_abi::handles::SiftTwoCoverage>,
    streamed: Option<&mut i32>,
    fold_out: &mut *mut c_void,
) -> Result<(), SiftError> {
    let (spec, inputs, arms, id_attnos): (*const c_void, *mut c_void, *mut PgList, *mut PgList) =
        (opt_raw(spec), opt_raw(inputs), opt_raw(arms), opt_raw(id_attnos));
    let (dim, spine, cx, desc): (*mut c_void, *mut c_void, *mut HostMemCtx, *mut c_void) =
        (opt_raw(dim), opt_raw(spine), opt_raw(cx), opt_raw(desc));
    let (shared_hash, existing_fold, cov, streamed): (*mut c_void, *mut c_void, *const c_void, *mut i32) =
        (opt_mut_raw(shared_hash), opt_mut_raw(existing_fold), opt_raw(cov), opt_mut_raw(streamed));
    unsafe {
        *fold_out = ptr::null_mut();
        let n = if arms.is_null() { 0 } else { sift_r3_pg_list_len(arms.as_ref()) };
        let min_arms = if !cov.is_null() { 1 } else { 2 };
        let (mut wm, mut hm, mut exact_f) = (0, 0, false);
        u_pg_globals(&mut wm, &mut hm, &mut exact_f);
        if n < min_arms || n > 32 || sift_r3_pg_list_len(id_attnos.as_ref()) != n || exact_f {
            return Ok(());
        }
        let a0 = sift_r3_pg_list_nth(arms.as_ref(), 0).as_ptr();
        let mut ad = ptr::null_mut();
        let natts = t_pg_node_natts(&*a0.cast(), Some(&mut ad));
        let mut spine_keys = ptr::null_mut();
        if natts > (MAX_KEYS + MAX_AGGS) as i32 || (!dim.is_null() && !spine_supported(dim, natts, &mut spine_keys)) {
            return Ok(());
        }
        let pcx = u_pg_mcxt_create_rs(cx, c"sift two streaming")?;
        let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(pcx);
        let mut plan = StreamPlan::new(spec.cast(), natts as usize, !cov.is_null());
        plan.arms = vec![StreamArm::default(); n as usize];
        let mut opened = [ptr::null_mut(); 32];
        let mut hash = shared_hash;
        let mut probe: *mut c_void = ptr::null_mut();
        let mut fold = existing_fold;
        let body: Result<bool, SiftError> = (|| {
            for (a, (node, id_att)) in list_iter_ptr::<c_void>(arms.cast())
                .zip(sift_pg_base::pg::ast::list_iter_int(id_attnos.cast()))
                .enumerate()
            {
                let mut aok = false;
                two_stream_arm_inner(&mut plan.arms[a], &*node.cast(), id_att, natts, &mut aok)?;
                if !aok {
                    plan.arms.truncate(a);
                    break;
                }
                let arm_spec = &*(&*plan.arms[a].state).spec;
                let base_spec = &*(&*plan.arms[plan.base_idx].state).spec;
                if a == 0 || stream_rank(arm_spec) > stream_rank(base_spec) {
                    plan.base_idx = a;
                }
            }
            if (plan.arms.len() as i32) < min_arms
                || !two_stream_match_inner(&mut plan)
                || (!cov.is_null() && plan.arms.len() != n as usize)
            {
                return Ok(false);
            }
            let d_inputs = t_pg_fold_direct_inputs(inputs.cast::<PgList>().as_ref(), natts)?;
            if d_inputs.is_null() {
                return Ok(false);
            }
            let cov_ref = cov.cast::<CUnnestCoverage>().as_ref();
            let prefer_lazy = sift_f2_agg::two_preagg::cohort::stream_cov_prefer_lazy_star(
                cov_ref.is_some(),
                cov_ref.is_some_and(|c| c.any_covered),
            );
            let bi = plan.base_idx;
            let b_ast = plan.arms[bi].state;
            let b_ast_ref = &*b_ast;
            if !b_ast_ref.star.is_null() {
                opened[bi] = b_ast_ref.star;
                let rok = t_pg_star_open_route(&mut *b_ast, prefer_lazy)?;
                if !rok {
                    plan.arms.clear();
                }
            }
            for a in 0..plan.arms.len() {
                let ast = plan.arms[a].state;
                let ast_ref = &*ast;
                if a != bi && !ast_ref.star.is_null() {
                    opened[a] = ast_ref.star;
                    let rok = t_pg_star_open_route(&mut *ast, prefer_lazy)?;
                    if !rok
                        || !sift_agg_scope_routers_equal(
                            sift_pg_base::pg::borrow::PgRef::from_raw(b_ast_ref.sources.cast()),
                            sift_pg_base::pg::borrow::PgRef::from_raw(ast_ref.sources.cast()),
                        )
                    {
                        plan.arms.truncate(a);
                        break;
                    }
                }
            }
            if (plan.arms.len() as i32) < min_arms
                || (!cov.is_null() && plan.arms.len() != n as usize)
                || plan.base_idx >= plan.arms.len()
            {
                return Ok(false);
            }
            let mut bind_ok = false;
            two_stream_bind_inner(&mut plan, &mut bind_ok)?;
            if !bind_ok {
                return Ok(false);
            }
            if let Some(hash_cx) = hash_cx
                && hash.is_null()
                && !spine.is_null()
            {
                hash = crate::scope::leaf::call_host_init(ptr::null_mut(), |h_out, err| {
                    sift_rs_two_hash_new(dim.cast(), spine.cast(), hash_cx.as_ptr().cast(), pcx, true, h_out, &mut *err)
                })?
                .cast();
            }
            if !hash.is_null() {
                probe = new_probe(&*ad.cast())?.cast();
            }
            if !hash.is_null() && sift_two_hash_spilled(&*hash.cast()) {
                return Ok(false);
            }
            if fold.is_null() {
                fold = t_pg_fold_new(
                    &*spec.cast(),
                    inputs.cast::<PgList>().as_ref(),
                    fold_cx,
                    pcx.as_ref(),
                    desc.cast::<sift_abi::PgTupleDesc>().as_ref(),
                )?;
            }
            let table = (!hash.is_null())
                .then(|| (SpineTable::new(hash.cast(), spine_keys.cast::<PgList>().as_ref()), probe.cast()));
            let n_inputs = sift_r3_pg_list_len(inputs.cast::<PgList>().as_ref()) as usize;
            let scan = StreamScan {
                plan: &plan,
                fold: fold.cast(),
                inputs: opt_slice(d_inputs.cast(), n_inputs),
                spine: table,
                covered: cov_ref.map(|cov| StreamCoverage::new(cov)),
                complete: existing_fold.is_null() && plan.arms.len() == n as usize,
            };
            let scan_ok = scan.run(pcx.as_ref())?;
            if !scan_ok {
                return Ok(false);
            }
            close_stars(&mut opened);
            for arm in &plan.arms {
                let st = &mut *arm.state;
                sift_agg_fuse_detach(&mut *st.arm.as_mut_ptr().cast());
            }
            for node in list_iter_ptr::<c_void>(arms.cast()).skip(plan.arms.len()) {
                sift_pg_base::guard::call_host(|err| {
                    sift_rs_two_fold_arm(
                        &mut *fold.cast(),
                        node,
                        hash.cast::<sift_pg_agg_exec::two::hash::CTwoHash>().as_mut(),
                        &mut *err,
                    )
                })?;
            }
            if shared_hash.is_null() && !hash.is_null() && sift_two_hash_left(&*hash.cast()) {
                loop {
                    let sp = sift_two_hash_unmatched(&mut *hash.cast());
                    if sp.is_null() {
                        break;
                    }
                    sift_pg_base::guard::call_host(|err| {
                        sift_rs_two_fold_values(
                            &mut *fold.cast(),
                            d_inputs.cast(),
                            ptr::null(),
                            ptr::null(),
                            sp.cast(),
                            err,
                        )
                    })?;
                }
            }
            Ok(true)
        })();
        let ok = matches!(body, Ok(true));
        if shared_hash.is_null() && !hash.is_null() {
            sift_two_hash_close(&mut *hash.cast());
        }
        if !probe.is_null() {
            sift_pg_f2_storage::storage::leaf::custom_scan::ExecDropSingleTupleTableSlot::new(probe.cast()).query();
        }
        close_stars(&mut opened);
        if !ok && existing_fold.is_null() && !fold.is_null() {
            let grp = sift_rs_two_fold_group(fold.cast());
            sift_agg_group_free(grp.cast());
        }
        let mut res = body.map(|_| ());
        if res.is_ok() && !ok && shared_hash.is_null() && !hash.is_null() {
            res = t_pg_spine_rescan(&mut *spine);
        }
        if ok {
            *streamed = plan.arms.len() as i32;
        }
        drop(_mcxt);
        if !ok {
            MemoryContextDelete(pcx);
        }
        *fold_out = if ok { fold } else { ptr::null_mut() };
        res
    }
}
