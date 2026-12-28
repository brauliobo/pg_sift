use crate::abi::pg_leaves::{list_len, list_nth_i32, list_nth_oid, list_nth_ptr};
use crate::c::sift_host_alloc;
use crate::shared::externs as pg;
use crate::two::abi::{
    CTwoDim, CTwoPlan, TWO_DIM_INNER, TWO_DIM_SEMI, pg_bms_add_member, pg_bms_is_member,
    pg_bms_next_member, pg_lappend, pg_lappend_int, pg_lappend_oid, pg_pull_vars,
};
use crate::two::plan_exports::{
    sift_rs_two_join_dims_within_budget, sift_rs_two_resolve_vars_side,
    sift_rs_two_vars_in_step_rels,
};
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::{PgList, SiftErrBuf, SiftStatus};
pub unsafe fn vars_side(
    t: &CTwoPlan,
    e: *mut c_void,
    split_dim: c_int,
    eb: *mut SiftErrBuf,
) -> Result<c_int, SiftStatus> {
    unsafe {
        let vars = { pg_pull_vars(e.cast_const().cast(), false, eb) }?;
        let n = list_len(vars);
        let mut sides = Vec::with_capacity(n.max(0) as usize);
        for idx in 0..n {
            let mut s: c_int = -2;
            let super::abi::Variable {
                level,
                attribute,
                relation,
                ..
            } = { super::abi::variable(list_nth_ptr(vars, idx).cast()) }?;
            if level == 0 && attribute > 0 {
                let varno = relation as u32;
                if varno == t.srti {
                    s = 0;
                } else {
                    let lim = if split_dim < 0 {
                        t.ndims
                    } else {
                        split_dim + 1
                    };
                    for d in 0..lim {
                        let rels = { (*t.dim.add(d as usize)).rels };
                        if pg_bms_is_member(varno as c_int, rels) {
                            s = if split_dim < 0 {
                                d + 1
                            } else if d == split_dim {
                                1
                            } else {
                                0
                            };
                            break;
                        }
                    }
                }
            }
            sides.push(s);
        }
        Ok({ sift_rs_two_resolve_vars_side(&sides) })
    }
}
pub unsafe fn two_side(
    t: &CTwoPlan,
    e: *mut c_void,
    eb: *mut SiftErrBuf,
) -> Result<c_int, SiftStatus> {
    unsafe { vars_side(t, e, -1, eb) }
}
unsafe fn in_step_rels(
    t: &CTwoPlan,
    dim_idx: c_int,
    e: *mut c_void,
    eb: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    unsafe {
        let mut forbidden = false;
        let mut has_vars = false;
        {
            super::abi::check(pg::sift_two_pg_placeholder(
                &mut forbidden,
                &mut has_vars,
                e.cast(),
                eb,
            ))
        }?;
        if forbidden || !has_vars {
            return Ok(false);
        }
        let vars = { pg_pull_vars(e.cast_const().cast(), false, eb) }?;
        let n = list_len(vars);
        let mut sides = Vec::with_capacity(n.max(0) as usize);
        for idx in 0..n {
            let v = list_nth_ptr(vars, idx);
            let super::abi::Variable {
                level, attribute, ..
            } = { super::abi::variable(v.cast()) }?;
            let s = if level == 0 && attribute > 0 {
                { two_side(t, v.cast(), eb) }?
            } else {
                -1
            };
            sides.push(s);
        }
        Ok({ sift_rs_two_vars_in_step_rels(&sides, dim_idx) })
    }
}
unsafe fn dim_pair(
    t: &mut CTwoPlan,
    dim_idx: c_int,
    ri: *const c_void,
    eb: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    unsafe {
        let mut equality = false;
        let mut null_safe = false;
        let mut left_expr = core::ptr::null_mut();
        let mut right_expr = core::ptr::null_mut();
        let mut operator_id = 0;
        let mut collation_id = 0;
        {
            super::abi::check(pg::sift_two_pg_join(
                &mut equality,
                &mut null_safe,
                (ri.cast_mut()).cast(),
                &mut left_expr,
                &mut right_expr,
                &mut operator_id,
                &mut collation_id,
                eb,
            ))
        }?;
        if !equality {
            return Ok(false);
        }
        let opno = operator_id as u32;
        let collid = collation_id as u32;
        let l = { crate::two::plan::two_phvs(left_expr, t, eb) }?;
        let r = { crate::two::plan::two_phvs(right_expr, t, eb) }?;
        let mut left_volatile = false;
        let mut placeholder_flag1 = false;
        {
            super::abi::check(pg::sift_two_pg_placeholder(
                &mut left_volatile,
                &mut placeholder_flag1,
                l.cast(),
                eb,
            ))
        }?;
        let mut right_volatile = false;
        let mut placeholder_flag1 = false;
        {
            super::abi::check(pg::sift_two_pg_placeholder(
                &mut right_volatile,
                &mut placeholder_flag1,
                r.cast(),
                eb,
            ))
        }?;
        if left_volatile || right_volatile {
            return Ok(false);
        }
        let ls = { vars_side(t, l, dim_idx, eb) }?;
        let rs = { vars_side(t, r, dim_idx, eb) }?;
        if ls < 0 || rs < 0 || ls == rs {
            return Ok(false);
        }
        let left_has_vars =
            { super::ops::contains_vars(l.cast()).map_err(|e| crate::guard::write_error(eb, &e)) }?;
        let right_has_vars =
            { super::ops::contains_vars(r.cast()).map_err(|e| crate::guard::write_error(eb, &e)) }?;
        if !left_has_vars || !right_has_vars {
            return Ok(false);
        }
        let eff_op = if ls == 0 {
            opno
        } else {
            {
                crate::abi::pg_leaves::c_try(|| super::ops::get_commutator(opno))
                    .map_err(|e| crate::guard::write_error(eb, &e))
            }?
        };
        let d = { &mut *t.dim.add(dim_idx as usize) };
        d.cell_keys = ({
            pg_lappend(
                d.cell_keys.cast(),
                if ls == 0 { l.cast() } else { r.cast() },
                eb,
            )
        }?)
        .cast();
        d.spine_keys = { pg_lappend(d.spine_keys, if ls == 0 { r.cast() } else { l.cast() }, eb) }?;
        d.ops = { pg_lappend_oid(d.ops, eff_op, eb) }?;
        d.colls = { pg_lappend_oid(d.colls, collid, eb) }?;
        d.null_safe = { pg_lappend_int(d.null_safe, c_int::from(null_safe), eb) }?;
        Ok(eff_op != 0)
    }
}
struct JoinStep {
    restrictlist: *mut PgList,
    dim: *mut sift_abi::HostRelOptInfo,
    kind: c_int,
}
unsafe fn decompose_join(
    t: &CTwoPlan,
    mut p: *const sift_abi::handles::Path,
    steps: &mut Vec<JoinStep>,
) -> Result<bool, SiftStatus> {
    let mut depth = 0usize;
    while depth < 256 {
        depth += 1;
        let mut in_outer = false;
        let mut in_inner = false;
        let mut path_kind = 0;
        let mut outer = core::ptr::null_mut();
        let mut inner = core::ptr::null_mut();
        let mut restrictlist = core::ptr::null_mut();
        let mut join_type = 0;
        unsafe {
            super::abi::check(pg::sift_two_pg_path(
                &mut in_outer,
                &mut in_inner,
                &mut path_kind,
                (p.cast_mut()).cast(),
                t.rel.cast(),
                &mut outer,
                &mut inner,
                &mut restrictlist,
                &mut join_type,
            ))
        }?;
        if path_kind == 1 {
            return Ok(true); // reached t->rel
        }
        if path_kind != 2 {
            return Ok(false);
        }
        let jtag = join_type as u8;
        if in_outer == in_inner {
            return Ok(false);
        }
        let arms_child = if in_outer { outer } else { inner };
        let dim_child = if in_outer { inner } else { outer };
        let mut unique_dimension = false;
        let mut projected = false;
        let mut dimension_rel = core::ptr::null_mut();
        unsafe {
            super::abi::check(pg::sift_two_pg_unique(
                &mut unique_dimension,
                &mut projected,
                dim_child.cast(),
                arms_child.cast(),
                t.rel.cast(),
                &mut dimension_rel,
            ))
        }?;
        let k = sift_agg_two::plan_cost::classify_join_dim_kind(
            jtag,
            in_outer,
            in_inner,
            unique_dimension,
            projected,
        );
        if k < 0 {
            return Ok(false);
        }
        steps.push(JoinStep {
            restrictlist: restrictlist.cast(),
            dim: dimension_rel.cast(),
            kind: k,
        });
        p = arms_child.cast();
    }
    Ok(false)
}
unsafe fn dim_join(
    t: &mut CTwoPlan,
    dim_idx: c_int,
    restrictlist: *const PgList,
    eb: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    unsafe {
        let n = list_len(restrictlist);
        let dkind = { (*t.dim.add(dim_idx as usize)).kind };
        for i in 0..n {
            let ri = list_nth_ptr(restrictlist, i);
            let mut pushed_down = false;
            let mut clause = core::ptr::null_mut();
            {
                super::abi::check(pg::sift_two_pg_restriction(
                    &mut pushed_down,
                    ri.cast(),
                    &mut clause,
                ))
            }?;
            let post = dkind != TWO_DIM_INNER && dkind != TWO_DIM_SEMI && pushed_down;
            if !post && { dim_pair(t, dim_idx, ri.cast_const().cast(), eb) }? {
                continue;
            }
            let e = { crate::two::plan::two_phvs(clause, t, eb) }?;
            if !{ in_step_rels(t, dim_idx, e, eb) }? {
                return Ok(false);
            }
            if post {
                t.post_quals = ({ pg_lappend(t.post_quals.cast(), e.cast(), eb) }?).cast();
            } else {
                let d = { &mut *t.dim.add(dim_idx as usize) };
                d.match_quals = ({ pg_lappend(d.match_quals.cast(), e.cast(), eb) }?).cast();
            }
        }
        Ok({ !(*t.dim.add(dim_idx as usize)).cell_keys.is_null() })
    }
}
unsafe fn try_join_path(
    t: &mut CTwoPlan,
    p: *const c_void,
    eb: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    unsafe {
        let mut steps = Vec::new();
        if !{ decompose_join(t, p.cast(), &mut steps) }? || steps.is_empty() {
            return Ok(false);
        }
        steps.reverse();
        t.ndims = steps.len() as c_int;
        let raw = {
            sift_host_alloc(
                ptr::null_mut(),
                ptr::null_mut(),
                steps.len() * size_of::<CTwoDim>(),
                0,
                true,
                eb,
            )
        };
        if raw.is_null() {
            return Err(SiftStatus::ErrOom);
        }
        t.dim = raw.cast::<CTwoDim>();
        t.post_quals = ptr::null_mut();
        let mut drows = Vec::with_capacity(steps.len());
        let mut dwidths = Vec::with_capacity(steps.len());
        let mut dnattrs = Vec::with_capacity(steps.len());
        for (d, step) in steps.iter().enumerate() {
            let (valid, dimension_rows, dimension_width, columns, relids, cheapest) = {
                super::ops::dimension_info(t.root.cast(), step.dim)
                    .map_err(|e| crate::guard::write_error(eb, &e))
            }?;
            let dim = { &mut *t.dim.add(d) };
            dim.rel = step.dim.cast();
            dim.rels = relids;
            dim.path = cheapest.cast();
            dim.kind = step.kind;
            if !valid {
                return Ok(false);
            }
            drows.push(dimension_rows);
            dwidths.push(dimension_width as c_int);
            dnattrs.push(columns as c_int);
        }
        let budget = { crate::host::sift_hash_budget() } as f64;
        if !{ sift_rs_two_join_dims_within_budget(&drows, &dwidths, &dnattrs, budget) } {
            return Ok(false);
        }
        for (d, step) in steps.iter().enumerate() {
            if !{ dim_join(t, d as c_int, step.restrictlist, eb) }? {
                return Ok(false);
            }
        }
        Ok(true)
    }
}
pub unsafe fn two_candidates(
    root: *mut sift_abi::HostPlannerInfo,
    input: *mut c_void,
    eb: *mut SiftErrBuf,
) -> Result<*mut c_void, SiftStatus> {
    unsafe {
        let mut arms_relation = false;
        let mut relation_kind = 0;
        let mut base = core::ptr::null_mut();
        {
            super::abi::check(pg::sift_two_pg_relkind(
                &mut arms_relation,
                &mut relation_kind,
                root.cast(),
                input.cast(),
                &mut base,
            ))
        }?;
        if relation_kind == 1 {
            return Ok(if arms_relation {
                ({ pg_lappend(ptr::null_mut(), input.cast(), eb) }?).cast()
            } else {
                ptr::null_mut()
            });
        }
        if relation_kind != 2 {
            return Ok(ptr::null_mut());
        }
        let mut cands: *mut c_void = ptr::null_mut();
        let mut idx = -1;
        loop {
            idx = pg_bms_next_member(base.cast(), idx);
            if idx < 0 {
                break;
            }
            let mut candidate = false;
            let mut candidate_rel = core::ptr::null_mut();
            {
                super::abi::check(pg::sift_two_pg_base_rel(
                    &mut candidate,
                    i64::from(idx),
                    root.cast(),
                    &mut candidate_rel,
                    eb,
                ))
            }?;
            if candidate {
                cands = { pg_lappend(cands.cast(), candidate_rel.cast(), eb) }?.cast();
            }
        }
        Ok(cands)
    }
}
pub unsafe fn two_from(
    t: &mut CTwoPlan,
    cand: *mut c_void,
    eb: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    unsafe {
        let mut base_relation = false;
        let mut pathlist = core::ptr::null_mut();
        let mut relation_id = 0;
        {
            super::abi::check(pg::sift_two_pg_relid(
                &mut base_relation,
                cand.cast(),
                t.input.cast(),
                &mut pathlist,
                &mut relation_id,
            ))
        }?;
        t.rel = cand.cast();
        t.srti = relation_id as u32;
        if base_relation {
            return Ok(true);
        }
        let npaths = list_len(pathlist.cast());
        let mut best = CTwoPlan::default();
        let mut best_cost = -1.0f64;
        for i in 0..npaths {
            let p = list_nth_ptr(pathlist.cast(), i);
            let mut trial = *t;
            if { try_join_path(&mut trial, p.cast_const().cast(), eb) }? {
                let mut dcost = 0.0f64;
                for d in 0..trial.ndims {
                    let mut cost_cost0 = 0.0;
                    {
                        super::abi::check(pg::sift_two_pg_cost(
                            &mut cost_cost0,
                            ((*trial.dim.add(d as usize)).path).cast(),
                        ))
                    }?;
                    dcost += cost_cost0;
                }
                if best_cost < 0.0 || dcost < best_cost {
                    best = trial;
                    best_cost = dcost;
                }
            }
        }
        if best_cost < 0.0 {
            return Ok(false);
        }
        *t = best;
        Ok(true)
    }
}
pub unsafe fn two_pack_dims(
    dims_raw: *mut c_void,
    narms: c_int,
    custom_plans: *mut PgList,
    inputs: &mut *mut PgList,
    eb: *mut SiftErrBuf,
) -> Result<*mut c_void, SiftStatus> {
    unsafe {
        if dims_raw.is_null() {
            return Ok(ptr::null_mut());
        }
        let raw_list = list_nth_ptr(dims_raw.cast(), 0);
        let post0 = list_nth_ptr(dims_raw.cast(), 1);
        let ndims = list_len(raw_list.cast());
        let mut rels_v = Vec::with_capacity(ndims as usize);
        let mut tlists_v = Vec::with_capacity(ndims as usize);
        let mut offs_v = Vec::with_capacity(ndims as usize);
        let mut offset = 0;
        for d in 0..ndims {
            let entry = list_nth_ptr(raw_list.cast(), d);
            let il = list_nth_ptr(entry.cast(), 1);
            let mut r: *mut sift_abi::PgBitmapset = ptr::null_mut();
            let nil = list_len(il.cast());
            for k in 0..nil {
                let m = list_nth_i32(il.cast(), k);
                r = { pg_bms_add_member(r, m, eb) }?;
            }
            let dp = list_nth_ptr(custom_plans, narms + d);
            let mut tl = core::ptr::null_mut();
            { super::abi::check(pg::sift_two_pg_targets(dp.cast(), &mut tl)) }?;
            rels_v.push(r);
            tlists_v.push(tl);
            offs_v.push(offset);
            offset += list_len(tl.cast());
        }
        let mutate = |node: *mut c_void,
                      outer_dim: c_int,
                      earlier_inner: bool|
         -> Result<*mut c_void, SiftStatus> {
            let mut rewritten = core::ptr::null_mut();
            {
                super::abi::check(pg::sift_two_pg_dim_vars(
                    earlier_inner,
                    i64::from(ndims),
                    i64::from(outer_dim),
                    node.cast(),
                    (rels_v.as_ptr().cast_mut()).cast(),
                    (tlists_v.as_ptr().cast_mut()).cast(),
                    (offs_v.as_ptr().cast_mut()).cast(),
                    &mut rewritten,
                    eb,
                ))
            }?;
            Ok(rewritten.cast())
        };
        *inputs = mutate((*inputs).cast(), -1, false)?.cast();
        let post = mutate(post0.cast(), -1, false)?;
        let mut packed: *mut PgList = ptr::null_mut();
        for d in 0..ndims {
            let entry = list_nth_ptr(raw_list.cast(), d);
            let ops = list_nth_ptr(entry.cast(), 4);
            let mut ops4 = { pg_lappend(ptr::null_mut(), list_nth_ptr(ops.cast(), 0), eb) }?;
            ops4 = { pg_lappend(ops4, list_nth_ptr(ops.cast(), 1), eb) }?;
            ops4 = { pg_lappend(ops4, list_nth_ptr(ops.cast(), 2), eb) }?;
            ops4 = {
                pg_lappend(
                    ops4,
                    mutate(list_nth_ptr(ops.cast(), 3).cast(), d, true)?.cast(),
                    eb,
                )
            }?;
            let mut item = { pg_lappend(ptr::null_mut(), list_nth_ptr(entry.cast(), 0), eb) }?;
            item = {
                pg_lappend(
                    item,
                    mutate(list_nth_ptr(entry.cast(), 2).cast(), -1, false)?.cast(),
                    eb,
                )
            }?;
            item = {
                pg_lappend(
                    item,
                    mutate(list_nth_ptr(entry.cast(), 3).cast(), d, false)?.cast(),
                    eb,
                )
            }?;
            item = { pg_lappend(item, ops4.cast(), eb) }?;
            packed = { pg_lappend(packed, item.cast(), eb) }?;
        }
        let mut res = { pg_lappend(ptr::null_mut(), packed.cast(), eb) }?;
        res = { pg_lappend(res, post.cast(), eb) }?;
        Ok(res.cast())
    }
}
pub unsafe fn two_outer_parallel_safe(
    t: &CTwoPlan,
    output_rel: *mut c_void,
    having: *mut c_void,
    eb: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    unsafe {
        let mut inputs_safe = false;
        {
            super::abi::check(pg::sift_two_pg_parallel(
                &mut inputs_safe,
                t.root.cast(),
                t.inputs.cast(),
                having.cast(),
                output_rel.cast(),
                t.post_quals.cast(),
                eb,
            ))
        }?;
        if !inputs_safe {
            return Ok(false);
        }
        for dm in { sift_pg_base::guard::opt_slice(t.dim, t.ndims.max(0) as usize) } {
            let nops = list_len(dm.ops);
            for k in 0..nops {
                let op = list_nth_oid(dm.ops, k);
                if !{
                    super::ops::hash_parallel_safe(op)
                        .map_err(|e| crate::guard::write_error(eb, &e))
                }? {
                    return Ok(false);
                }
            }
            let mut dimension_safe = false;
            {
                super::abi::check(pg::sift_two_pg_safe(
                    &mut dimension_safe,
                    t.root.cast(),
                    dm.cell_keys.cast(),
                    dm.spine_keys.cast(),
                    dm.match_quals.cast(),
                    eb,
                ))
            }?;
            if !dimension_safe {
                return Ok(false);
            }
        }
        if t.sorted {
            let ns = list_len(t.sort.cast());
            for i in 0..ns {
                let s = list_nth_ptr(t.sort.cast(), i);
                let op = list_nth_i32(s.cast(), 1) as u32;
                if !{
                    super::ops::sort_parallel_safe(op)
                        .map_err(|e| crate::guard::write_error(eb, &e))
                }? {
                    return Ok(false);
                }
            }
        }
        Ok(true)
    }
}
