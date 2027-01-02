use crate::abi::pg_leaves::{list_len, list_nth_i32, list_nth_ptr};
use crate::shared::externs as pg;
use crate::two::abi::{
    CTwoDim, CTwoPlan, TWO_DIM_INNER, TWO_DIM_SEMI, pg_bms_add_member, pg_bms_is_member, pg_bms_next_member,
    pg_lappend, pg_lappend_int, pg_lappend_oid, pg_pull_vars,
};
use crate::two::plan_exports::{
    sift_rs_two_join_dims_within_budget, sift_rs_two_resolve_vars_side, sift_rs_two_vars_in_step_rels,
};
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::PgList;
use sift_host::SiftError;
use sift_pg_base::pg::guarded;
pub fn vars_side(t: &CTwoPlan, e: Option<&sift_abi::PgNode>, split_dim: c_int) -> Result<c_int, SiftError> {
    let e = e.map_or(ptr::null(), ptr::from_ref);
    unsafe {
        let vars = pg_pull_vars(e.as_ref(), false)?;
        let n = list_len(vars.cast::<PgList>().as_ref());
        let mut sides = Vec::with_capacity(n.max(0) as usize);
        for v in crate::abi::pg_leaves::list_iter_ptr::<u8>(vars.cast()) {
            let mut s: c_int = -2;
            let super::abi::Variable { level, attribute, relation, .. } =
                super::abi::variable(v.cast::<sift_abi::PgNode>().as_ref());
            if level == 0 && attribute > 0 {
                let varno = relation as u32;
                if varno == t.srti {
                    s = 0;
                } else {
                    let lim = if split_dim < 0 { t.ndims } else { split_dim + 1 };
                    for d in 0..lim {
                        let rels = (*t.dim.add(d as usize)).rels;
                        if pg_bms_is_member(varno as c_int, rels.as_ref()) {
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
        Ok(sift_rs_two_resolve_vars_side(&sides))
    }
}
pub fn two_side(t: &CTwoPlan, e: Option<&sift_abi::PgNode>) -> Result<c_int, SiftError> {
    vars_side(t, e, -1)
}
fn in_step_rels(t: &CTwoPlan, dim_idx: c_int, e: Option<&sift_abi::PgNode>) -> Result<bool, SiftError> {
    let e = e.map_or(ptr::null_mut(), |p| ptr::from_ref(p).cast_mut());
    unsafe {
        let mut forbidden = false;
        let mut has_vars = false;

        crate::guard::call_host(|eb| pg::sift_two_pg_placeholder(&mut forbidden, &mut has_vars, e.cast(), eb))?;
        if forbidden || !has_vars {
            return Ok(false);
        }
        let vars = pg_pull_vars(e.as_ref(), false)?;
        let n = list_len(vars.cast::<PgList>().as_ref());
        let mut sides = Vec::with_capacity(n.max(0) as usize);
        for v in crate::abi::pg_leaves::list_iter_ptr::<u8>(vars.cast()) {
            let super::abi::Variable { level, attribute, .. } =
                super::abi::variable(v.cast::<sift_abi::PgNode>().as_ref());
            let s = if level == 0 && attribute > 0 { two_side(t, v.cast::<sift_abi::PgNode>().as_ref())? } else { -1 };
            sides.push(s);
        }
        Ok(sift_rs_two_vars_in_step_rels(&sides, dim_idx))
    }
}
fn dim_pair(t: &mut CTwoPlan, dim_idx: c_int, ri: &mut sift_pg_base::sys::pg::RestrictInfo) -> Result<bool, SiftError> {
    unsafe {
        let mut equality = false;
        let mut null_safe = false;
        let mut left_expr = core::ptr::null_mut();
        let mut right_expr = core::ptr::null_mut();
        let mut operator_id = 0;
        let mut collation_id = 0;

        crate::guard::call_host(|eb| {
            pg::sift_two_pg_join(
                &mut equality,
                &mut null_safe,
                ri,
                &mut left_expr,
                &mut right_expr,
                &mut operator_id,
                &mut collation_id,
                eb,
            )
        })?;
        if !equality {
            return Ok(false);
        }
        let opno = operator_id as u32;
        let collid = collation_id as u32;
        let l = crate::two::plan::two_phvs(left_expr.cast::<sift_abi::PgNode>().as_ref(), t)?;
        let r = crate::two::plan::two_phvs(right_expr.cast::<sift_abi::PgNode>().as_ref(), t)?;
        let mut left_volatile = false;
        let mut placeholder_flag1 = false;

        crate::guard::call_host(|eb| {
            pg::sift_two_pg_placeholder(&mut left_volatile, &mut placeholder_flag1, l.cast(), eb)
        })?;
        let mut right_volatile = false;
        let mut placeholder_flag1 = false;

        crate::guard::call_host(|eb| {
            pg::sift_two_pg_placeholder(&mut right_volatile, &mut placeholder_flag1, r.cast(), eb)
        })?;
        if left_volatile || right_volatile {
            return Ok(false);
        }
        let ls = vars_side(t, l.cast::<sift_abi::PgNode>().as_ref(), dim_idx)?;
        let rs = vars_side(t, r.cast::<sift_abi::PgNode>().as_ref(), dim_idx)?;
        if ls < 0 || rs < 0 || ls == rs {
            return Ok(false);
        }
        let left_has_vars = super::ops::contains_vars(l.cast::<sift_abi::PgNode>().as_ref())?;
        let right_has_vars = super::ops::contains_vars(r.cast::<sift_abi::PgNode>().as_ref())?;
        if !left_has_vars || !right_has_vars {
            return Ok(false);
        }
        let eff_op = if ls == 0 { opno } else { guarded::get_commutator(opno)? };
        let d = &mut *t.dim.add(dim_idx as usize);
        d.cell_keys = pg_lappend(d.cell_keys.as_mut(), if ls == 0 { l.cast() } else { r.cast() })?;
        d.spine_keys = pg_lappend(d.spine_keys.as_mut(), if ls == 0 { r.cast() } else { l.cast() })?;
        d.ops = pg_lappend_oid(d.ops.as_mut(), eff_op)?;
        d.colls = pg_lappend_oid(d.colls.as_mut(), collid)?;
        d.null_safe = pg_lappend_int(d.null_safe.as_mut(), c_int::from(null_safe))?;
        Ok(eff_op != 0)
    }
}
struct JoinStep {
    restrictlist: *mut PgList,
    dim: *mut sift_abi::HostRelOptInfo,
    kind: c_int,
}
fn decompose_join(t: &CTwoPlan, p: &sift_pg_base::sys::pg::Path, steps: &mut Vec<JoinStep>) -> Result<bool, SiftError> {
    let mut p = ptr::from_ref(p);
    unsafe {
        for _ in 0..256 {
            let mut in_outer = false;
            let mut in_inner = false;
            let mut path_kind = 0;
            let mut outer = core::ptr::null_mut();
            let mut inner = core::ptr::null_mut();
            let mut restrictlist = core::ptr::null_mut();
            let mut join_type = 0;

            crate::guard::call_host(|_| {
                pg::sift_two_pg_path(
                    &mut in_outer,
                    &mut in_inner,
                    &mut path_kind,
                    p.cast_mut(),
                    t.rel.cast(),
                    &mut outer,
                    &mut inner,
                    &mut restrictlist,
                    &mut join_type,
                )
            })?;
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

            crate::guard::call_host(|_| {
                pg::sift_two_pg_unique(
                    &mut unique_dimension,
                    &mut projected,
                    dim_child.cast(),
                    arms_child.cast(),
                    t.rel.cast(),
                    &mut dimension_rel,
                )
            })?;
            let k =
                sift_agg_two::plan_cost::classify_join_dim_kind(jtag, in_outer, in_inner, unique_dimension, projected);
            if k < 0 {
                return Ok(false);
            }
            steps.push(JoinStep { restrictlist: restrictlist.cast(), dim: dimension_rel.cast(), kind: k });
            p = arms_child.cast();
        }
        Ok(false)
    }
}
fn dim_join(t: &mut CTwoPlan, dim_idx: c_int, restrictlist: Option<&PgList>) -> Result<bool, SiftError> {
    let restrictlist = restrictlist.map_or(ptr::null(), ptr::from_ref);
    unsafe {
        let dkind = (*t.dim.add(dim_idx as usize)).kind;
        for ri in crate::abi::pg_leaves::list_iter_ptr::<u8>(restrictlist.cast()) {
            let pushed_down = sift_pg_base::sys::pg_rinfo_is_pushed_down(ri.cast());
            let clause = sift_pg_base::sys::pg_rinfo_clause(ri.cast());
            let post = dkind != TWO_DIM_INNER && dkind != TWO_DIM_SEMI && pushed_down;
            if !post && dim_pair(t, dim_idx, &mut *ri.cast())? {
                continue;
            }
            let e = crate::two::plan::two_phvs(clause.cast::<sift_abi::PgNode>().as_ref(), t)?;
            if !in_step_rels(t, dim_idx, e.cast::<sift_abi::PgNode>().as_ref())? {
                return Ok(false);
            }
            if post {
                t.post_quals = pg_lappend(t.post_quals.as_mut(), e.cast())?;
            } else {
                let d = &mut *t.dim.add(dim_idx as usize);
                d.match_quals = pg_lappend(d.match_quals.as_mut(), e.cast())?;
            }
        }
        Ok(!(*t.dim.add(dim_idx as usize)).cell_keys.is_null())
    }
}
fn try_join_path(t: &mut CTwoPlan, p: &sift_pg_base::sys::pg::Path) -> Result<bool, SiftError> {
    unsafe {
        let mut steps = Vec::new();
        if !{ decompose_join(t, p, &mut steps) }? || steps.is_empty() {
            return Ok(false);
        }
        steps.reverse();
        t.ndims = steps.len() as c_int;
        let raw = crate::common::pg_alloc_bytes(ptr::null_mut(), steps.len() * size_of::<CTwoDim>(), 0, true)?;
        t.dim = raw.cast::<CTwoDim>();
        t.post_quals = ptr::null_mut();
        let mut drows = Vec::with_capacity(steps.len());
        let mut dwidths = Vec::with_capacity(steps.len());
        let mut dnattrs = Vec::with_capacity(steps.len());
        for (d, step) in steps.iter().enumerate() {
            let (valid, dimension_rows, dimension_width, columns, relids, cheapest) =
                super::ops::dimension_info(&mut *t.root, &mut *step.dim)?;
            let dim = &mut *t.dim.add(d);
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
        let budget = crate::host::sift_hash_budget() as f64;
        if !{ sift_rs_two_join_dims_within_budget(&drows, &dwidths, &dnattrs, budget) } {
            return Ok(false);
        }
        for (d, step) in steps.iter().enumerate() {
            if !dim_join(t, d as c_int, step.restrictlist.as_ref())? {
                return Ok(false);
            }
        }
        Ok(true)
    }
}
pub fn two_candidates(
    root: &mut sift_abi::HostPlannerInfo,
    input: &mut sift_abi::HostRelOptInfo,
) -> Result<*mut c_void, SiftError> {
    unsafe {
        let mut arms_relation = false;
        let mut relation_kind = 0;
        let mut base = core::ptr::null_mut();

        crate::guard::call_host(|_| {
            pg::sift_two_pg_relkind(
                &mut arms_relation,
                &mut relation_kind,
                ptr::from_mut(root).cast(),
                ptr::from_mut(input).cast(),
                &mut base,
            )
        })?;
        if relation_kind == 1 {
            return Ok(if arms_relation {
                (pg_lappend(None, ptr::from_mut(input).cast())?).cast()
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
            idx = pg_bms_next_member(base.cast::<sift_abi::PgBitmapset>().as_ref(), idx);
            if idx < 0 {
                break;
            }
            let mut candidate = false;
            let mut candidate_rel = core::ptr::null_mut();

            crate::guard::call_host(|eb| {
                pg::sift_two_pg_base_rel(
                    &mut candidate,
                    i64::from(idx),
                    ptr::from_mut(root).cast(),
                    &mut candidate_rel,
                    eb,
                )
            })?;
            if candidate {
                cands = pg_lappend(cands.cast::<PgList>().as_mut(), candidate_rel.cast())?.cast();
            }
        }
        Ok(cands)
    }
}
pub fn two_from(t: &mut CTwoPlan, cand: &mut sift_abi::HostRelOptInfo) -> Result<bool, SiftError> {
    unsafe {
        let relation_id = sift_pg_base::sys::pg_relopt_relid(ptr::from_mut(cand).cast());
        let base_relation =
            sift_pg_base::sys::pg_relopt_reloptkind(t.input.cast()) == sift_pg_base::sys::pg_layout().relopt_baserel;
        let pathlist = sift_pg_base::sys::pg_relopt_pathlist(t.input.cast());
        t.rel = cand;
        t.srti = relation_id;
        if base_relation {
            return Ok(true);
        }
        let mut best = CTwoPlan::default();
        let mut best_cost = -1.0f64;
        for p in crate::abi::pg_leaves::list_iter_ptr::<u8>(pathlist.cast()) {
            let mut trial = *t;
            if try_join_path(&mut trial, &*p.cast())? {
                let mut dcost = 0.0f64;
                for d in 0..trial.ndims {
                    dcost += sift_pg_base::sys::pg_path_total((*trial.dim.add(d as usize)).path.cast());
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
pub fn two_pack_dims(
    dims_raw: Option<&PgList>,
    narms: c_int,
    custom_plans: Option<&PgList>,
    inputs: &mut *mut PgList,
) -> Result<*mut c_void, SiftError> {
    let Some(dims_raw) = dims_raw else {
        return Ok(ptr::null_mut());
    };
    let custom_plans = custom_plans.map_or(ptr::null(), ptr::from_ref);
    unsafe {
        let raw_list = list_nth_ptr(Some(dims_raw), 0);
        let post0 = list_nth_ptr(Some(dims_raw), 1);
        let ndims = list_len(raw_list.cast::<PgList>().as_ref());
        let mut rels_v = Vec::with_capacity(ndims as usize);
        let mut tlists_v = Vec::with_capacity(ndims as usize);
        let mut offs_v = Vec::with_capacity(ndims as usize);
        let mut offset = 0;
        for (entry, dp) in crate::abi::pg_leaves::list_iter_ptr::<u8>(raw_list.cast())
            .zip(crate::abi::pg_leaves::list_iter_ptr::<u8>(custom_plans.cast()).skip(narms as usize))
        {
            let il = list_nth_ptr(entry.cast::<PgList>().as_ref(), 1);
            let mut r: *mut sift_abi::PgBitmapset = ptr::null_mut();
            for m in crate::abi::pg_leaves::list_iter_int(il.cast()) {
                r = pg_bms_add_member(r.as_mut(), m)?;
            }
            let tl = sift_pg_base::sys::pg_plan_targetlist(dp.cast()).cast::<c_void>();
            rels_v.push(r);
            tlists_v.push(tl);
            offs_v.push(offset);
            offset += list_len(tl.cast::<PgList>().as_ref());
        }
        let mut mutate = |node: *mut c_void, outer_dim: c_int, earlier_inner: bool| -> Result<*mut c_void, SiftError> {
            let mut rewritten = core::ptr::null_mut();

            crate::guard::call_host(|eb| {
                pg::sift_two_pg_dim_vars(
                    earlier_inner,
                    i64::from(ndims),
                    i64::from(outer_dim),
                    node.cast(),
                    rels_v.as_mut_ptr().cast(),
                    tlists_v.as_mut_ptr().cast(),
                    offs_v.as_mut_ptr().cast(),
                    &mut rewritten,
                    eb,
                )
            })?;
            Ok(rewritten.cast())
        };
        *inputs = mutate((*inputs).cast(), -1, false)?.cast();
        let post = mutate(post0.cast(), -1, false)?;
        let mut packed: *mut PgList = ptr::null_mut();
        for (d, entry) in crate::abi::pg_leaves::list_iter_ptr::<u8>(raw_list.cast()).enumerate() {
            let d = d as i32;
            let ops = list_nth_ptr(entry.cast::<PgList>().as_ref(), 4);
            let mut ops4 = pg_lappend(None, list_nth_ptr(ops.cast::<PgList>().as_ref(), 0))?;
            ops4 = pg_lappend(ops4.as_mut(), list_nth_ptr(ops.cast::<PgList>().as_ref(), 1))?;
            ops4 = pg_lappend(ops4.as_mut(), list_nth_ptr(ops.cast::<PgList>().as_ref(), 2))?;
            ops4 = pg_lappend(
                ops4.as_mut(),
                mutate(list_nth_ptr(ops.cast::<PgList>().as_ref(), 3).cast(), d, true)?.cast(),
            )?;
            let mut item = pg_lappend(None, list_nth_ptr(entry.cast::<PgList>().as_ref(), 0))?;
            item = pg_lappend(
                item.as_mut(),
                mutate(list_nth_ptr(entry.cast::<PgList>().as_ref(), 2).cast(), -1, false)?.cast(),
            )?;
            item = pg_lappend(
                item.as_mut(),
                mutate(list_nth_ptr(entry.cast::<PgList>().as_ref(), 3).cast(), d, false)?.cast(),
            )?;
            item = pg_lappend(item.as_mut(), ops4.cast())?;
            packed = pg_lappend(packed.as_mut(), item.cast())?;
        }
        let mut res = pg_lappend(None, packed.cast())?;
        res = pg_lappend(res.as_mut(), post.cast())?;
        Ok(res.cast())
    }
}
pub fn two_outer_parallel_safe(
    t: &CTwoPlan,
    output_rel: &sift_abi::HostRelOptInfo,
    having: Option<&PgList>,
) -> Result<bool, SiftError> {
    let having = having.map_or(ptr::null_mut(), |h| ptr::from_ref(h).cast_mut());
    unsafe {
        let mut inputs_safe = false;

        crate::guard::call_host(|eb| {
            pg::sift_two_pg_parallel(
                &mut inputs_safe,
                t.root.cast(),
                t.inputs.cast(),
                having.cast(),
                ptr::from_ref(output_rel).cast_mut().cast(),
                t.post_quals.cast(),
                eb,
            )
        })?;
        if !inputs_safe {
            return Ok(false);
        }
        for dm in sift_pg_base::guard::opt_slice(t.dim, t.ndims.max(0) as usize) {
            for op in crate::abi::pg_leaves::list_iter_oid(dm.ops.cast()) {
                if !{ super::ops::hash_parallel_safe(op) }? {
                    return Ok(false);
                }
            }
            let mut dimension_safe = false;

            crate::guard::call_host(|eb| {
                pg::sift_two_pg_safe(
                    &mut dimension_safe,
                    t.root.cast(),
                    dm.cell_keys.cast(),
                    dm.spine_keys.cast(),
                    dm.match_quals.cast(),
                    eb,
                )
            })?;
            if !dimension_safe {
                return Ok(false);
            }
        }
        if t.sorted {
            for s in crate::abi::pg_leaves::list_iter_ptr::<u8>(t.sort.cast()) {
                let op = list_nth_i32(s.cast::<PgList>().as_ref(), 1) as u32;
                if !{ super::ops::sort_parallel_safe(op) }? {
                    return Ok(false);
                }
            }
        }
        Ok(true)
    }
}
