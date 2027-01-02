use crate::abi::pg_leaves::list_len;
use crate::abi::spec::CSiftAggCall;
use crate::shared::exec_vexpr_expr_str::CSiftAggCol;
use crate::shared::externs as pg;
use crate::two::abi::{
    CTwoArm, CTwoPlan, SIFT_AGG_MAX_KEYS, pg_bms_add_member, pg_bms_free, pg_bms_is_member, pg_equal,
    pg_expr_type_info, pg_lappend, pg_lappend_int, pg_list_member, pg_pull_vars,
};
use crate::two::disjoint::two_row_id;
use crate::two::plan_exports::{sift_rs_two_build_set_mask, sift_rs_two_is_numeric_gen_agg};
use crate::two::spine::two_side;
use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::PgList;
use sift_abi::agg::{SAGG_GEN_PG, SAGG_MAX, SAGG_MIN};
use sift_host::SiftError;
use sift_pg_base::abi::consts::{AGG_REFUSE_AGGREGATE, AGG_REFUSE_KEY, SIFT_AGG_SCALE_DATUM};
use sift_pg_base::pg::McxtOps;
pub const AGG_REFUSE_TWO_ARMS: u32 = 13;
fn pg_strdup_msg(s: &str) -> Result<*mut c_char, SiftError> {
    unsafe {
        let raw = crate::common::pg_alloc_bytes(ptr::null_mut(), s.len() + 1, 0, false)?;
        sift_pg_base::guard::write_cstr(raw, s.as_ref());
        Ok(raw.cast::<c_char>())
    }
}
pub fn refused(t: &mut CTwoPlan, code: u32, msg: &str) -> Result<bool, SiftError> {
    if t.why.is_null() {
        t.why_code = code;
        t.why = pg_strdup_msg(msg)?;
    }
    Ok(false)
}
pub fn two_phvs(n: Option<&sift_abi::PgNode>, t: &mut CTwoPlan) -> Result<*mut c_void, SiftError> {
    let mut rewritten = core::ptr::null_mut();
    unsafe {
        crate::guard::call_host(|eb| {
            pg::sift_two_pg_replace(
                n.map_or(ptr::null_mut(), |p| ptr::from_ref(p).cast_mut()),
                (t as *mut CTwoPlan).cast(),
                &mut rewritten,
                eb,
            )
        })
    }?;
    Ok(rewritten.cast())
}
fn add_arm(t: &mut CTwoPlan, rel: &mut sift_abi::HostRelOptInfo, vars: Option<&PgList>) -> Result<bool, SiftError> {
    let rel_p = ptr::from_mut(rel);
    let vars_p = vars.map_or(ptr::null_mut(), |p| ptr::from_ref(p).cast_mut());
    unsafe {
        let mut usable_value = false;
        let mut is_sift = false;
        let mut subroot = core::ptr::null_mut();
        let mut path = core::ptr::null_mut();
        let mut f = 0;

        crate::guard::call_host(|eb| {
            pg::sift_two_pg_subquery(&mut usable_value, &mut is_sift, rel_p.cast(), &mut subroot, &mut path, &mut f, eb)
        })?;
        let arm_no = t.narms + 1;
        if !usable_value {
            return refused(
                t,
                AGG_REFUSE_TWO_ARMS,
                &format!("arm {arm_no} is not a sub-select the outer statement reads alone"),
            );
        }
        let shape = sift_agg_two::plan_cost::check_arm_query_shape(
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
        );
        if shape == 1 {
            return refused(
                t,
                AGG_REFUSE_TWO_ARMS,
                &format!("arm {arm_no} is not an aggregate (it has DISTINCT, windows, grouping sets or no GROUP BY)"),
            );
        }
        if shape == 2 {
            return refused(t, AGG_REFUSE_TWO_ARMS, &format!("arm {arm_no} has an OFFSET 0 optimization fence"));
        }
        if shape == 3 {
            return refused(t, AGG_REFUSE_TWO_ARMS, &format!("arm {arm_no} has LIMIT without ORDER BY"));
        }
        let sub = subroot;
        if path.is_null() {
            return refused(t, AGG_REFUSE_TWO_ARMS, &format!("arm {arm_no} has no usable aggregate path"));
        }
        if is_sift {
            t.candidate = true;
        }
        let id = two_row_id(&*sub.cast())?;
        let mut cols: *mut PgList = ptr::null_mut();
        for var in crate::abi::pg_leaves::list_iter_ptr::<u8>(vars_p.cast()) {
            let mut tle_target_expr = core::ptr::null_mut();

            crate::guard::call_host(|eb| pg::sift_two_pg_tle(sub.cast(), var.cast(), &mut tle_target_expr, eb))?;
            let target_expr = tle_target_expr;
            if target_expr.is_null() {
                return refused(
                    t,
                    AGG_REFUSE_TWO_ARMS,
                    &format!("arm {arm_no} is not a sub-select the outer statement reads alone"),
                );
            }
            cols = {
                let target_expr = tle_target_expr;
                pg_lappend(cols.as_mut(), target_expr.cast())
            }?;
        }
        let scan_path = super::ops::subquery_path(
            &mut *t.root,
            &mut *rel_p,
            &mut *path.cast(),
            &*sub.cast(),
            vars_p.as_ref(),
            i64::from(t.ncols),
        )?;
        if t.narms == t.arm_capacity {
            t.arm_capacity = (t.arm_capacity * 2).max(1);
            let bytes = (t.arm_capacity as usize) * size_of::<CTwoArm>();
            let raw = if t.arm.is_null() {
                crate::common::pg_alloc_bytes(ptr::null_mut(), bytes, 0, false)?
            } else {
                crate::common::pg_realloc_bytes(t.arm.cast(), bytes)?
            };
            t.arm = raw.cast::<CTwoArm>();
        }
        {
            *t.arm.add(t.narms as usize) =
                CTwoArm { rel: rel_p.cast(), sub: sub.cast(), cols, id: id.cast(), path: scan_path.cast() };
        }
        t.narms += 1;
        Ok(true)
    }
}
fn collect_arms(
    t: &mut CTwoPlan,
    parent_rti: u32,
    parent_vars: Option<&PgList>,
    visited: &mut *mut sift_abi::PgBitmapset,
) -> Result<bool, SiftError> {
    let parent_vars_p = parent_vars.map_or(ptr::null_mut(), |p| ptr::from_ref(p).cast_mut());
    unsafe {
        if pg_bms_is_member(parent_rti as c_int, (*visited).as_ref()) {
            return refused(t, AGG_REFUSE_TWO_ARMS, "the UNION ALL arms contain a cycle");
        }
        *visited = pg_bms_add_member((*visited).as_mut(), parent_rti as c_int)?;
        let mut arl = core::ptr::null_mut();
        crate::guard::call_host(|_| pg::sift_two_pg_append_list(t.root.cast(), &mut arl))?;
        let mut found = false;
        for ai in crate::abi::pg_leaves::list_iter_ptr::<u8>(arl.cast()) {
            let (mut parent_matches, mut valid_child, mut inherited) = (false, false, false);
            let (mut child, mut child_vars, mut child_index) = (ptr::null_mut(), ptr::null_mut(), 0);
            crate::guard::call_host(|eb| {
                pg::sift_two_pg_append(
                    &mut parent_matches,
                    &mut valid_child,
                    &mut inherited,
                    i64::from(t.ncols),
                    t.root.cast(),
                    ai.cast(),
                    parent_vars_p.cast(),
                    &mut child,
                    &mut child_vars,
                    u64::from(parent_rti),
                    &mut child_index,
                    eb,
                )
            })?;
            if !parent_matches {
                continue;
            }
            found = true;
            if !valid_child {
                let arm_no = t.narms + 1;
                return refused(
                    t,
                    AGG_REFUSE_TWO_ARMS,
                    &format!("arm {arm_no} is not a sub-select the outer statement reads alone"),
                );
            }
            let child_rti = child_index as u32;
            if inherited {
                if !collect_arms(t, child_rti, child_vars.cast::<PgList>().as_ref(), visited)? {
                    return Ok(false);
                }
            } else if !add_arm(t, &mut *child.cast(), child_vars.cast::<PgList>().as_ref())? {
                return Ok(false);
            }
        }
        Ok(found && t.narms > 0)
    }
}
pub fn arms_of(t: &mut CTwoPlan) -> Result<bool, SiftError> {
    unsafe {
        let mut inherited = false;
        let mut column_count = 0;
        let mut arm_vars = core::ptr::null_mut();

        crate::guard::call_host(|eb| {
            pg::sift_two_pg_columns(
                &mut inherited,
                &mut column_count,
                t.root.cast(),
                t.rel.cast(),
                &mut arm_vars,
                u64::from(t.srti),
                eb,
            )
        })?;
        t.ncols = column_count as c_int;
        if !inherited {
            let rel = t.rel;
            return Ok(add_arm(t, &mut *rel, arm_vars.cast::<PgList>().as_ref())? && t.candidate);
        }
        let mut visited = ptr::null_mut();
        let found = collect_arms(t, t.srti, None, &mut visited)?;

        pg_bms_free(visited.as_mut());
        Ok(found && t.candidate)
    }
}
fn input_of(t: &mut CTwoPlan, e: Option<&sift_abi::PgNode>) -> Result<c_int, SiftError> {
    unsafe {
        let e2 = two_phvs(e, t)?;
        for (i, inp) in crate::abi::pg_leaves::list_iter_ptr::<u8>(t.inputs.cast()).enumerate() {
            if pg_equal(inp.cast::<sift_abi::PgNode>().as_ref(), e2.cast::<sift_abi::PgNode>().as_ref())? {
                return Ok((i + 1) as i32);
            }
        }
        t.inputs = pg_lappend(t.inputs.as_mut(), e2.cast())?;
        Ok(list_len(t.inputs.cast::<PgList>().as_ref()))
    }
}
fn cell_expr_ok(t: &mut CTwoPlan, e: Option<&sift_abi::PgNode>) -> Result<bool, SiftError> {
    unsafe {
        let e2 = two_phvs(e, t)?;
        let mut valid = false;
        crate::guard::call_host(|eb| pg::sift_two_pg_independent(&mut valid, e2.cast(), eb))?;
        if !valid {
            return Ok(false);
        }
        let vars = pg_pull_vars(e2.cast::<sift_abi::PgNode>().as_ref(), false)?;
        for v in crate::abi::pg_leaves::list_iter_ptr::<u8>(vars.cast()) {
            if two_side(t, v.cast::<sift_abi::PgNode>().as_ref())? < 0 {
                return Ok(false);
            }
        }
        Ok(true)
    }
}
fn input_col(t: &mut CTwoPlan, e: Option<&sift_abi::PgNode>) -> Result<CSiftAggCol, SiftError> {
    unsafe {
        let e2 = two_phvs(e, t)?;
        let (_, typid, _, collid) = pg_expr_type_info(e2.cast::<sift_abi::PgNode>().as_ref())?;
        let native = crate::host::sift_agg_type_native(typid);
        let attno = input_of(t, e2.cast::<sift_abi::PgNode>().as_ref())?;
        let mut col: CSiftAggCol = sift_pg_base::zero::FromZeros::new_zeroed();
        col.attno = attno;
        col.typid = typid;
        col.scale = if native { 0 } else { SIFT_AGG_SCALE_DATUM };
        col.collid = collid;
        Ok(col)
    }
}
pub fn compile_keys(t: &mut CTwoPlan) -> Result<bool, SiftError> {
    unsafe {
        let parse = sift_pg_base::sys::pg_planner_parse(t.root.cast());
        let sets = !sift_pg_base::sys::pg_query_grouping_sets(parse).is_null();
        let has_sort = !sift_pg_base::sys::pg_query_sort_clause(parse).is_null();
        let has_group = !sift_pg_base::sys::pg_query_group_clause(parse).is_null();
        let pgc = sift_pg_base::sys::pg_planner_groups(t.root.cast());
        let nge = list_len(t.group_exprs.cast::<PgList>().as_ref());
        let planner = sift_pg_base::pg::McxtRef::from_raw(ptr::null_mut());
        t.sorted = !sets && has_sort;
        let mut pgc_it = crate::abi::pg_leaves::list_iter_ptr::<u8>(pgc.cast());
        for e in crate::abi::pg_leaves::list_iter_ptr::<u8>(t.group_exprs.cast()).take(nge as usize) {
            let non_null_constant = sift_pg_base::sys::pg_node_tag(e.cast()) == sift_pg_base::sys::pg_layout().t_const
                && !sift_pg_base::sys::pg_const_isnull(e.cast());
            if non_null_constant && !sets {
                continue;
            }
            let nkeys = (*t.spec).keys.count();
            let ok = if (nkeys as usize) < SIFT_AGG_MAX_KEYS && cell_expr_ok(t, e.cast::<sift_abi::PgNode>().as_ref())?
            {
                let k = input_col(t, e.cast::<sift_abi::PgNode>().as_ref())?;
                let supported = super::ops::key_supported(k.typid, k.collid, k.scale as i16)?;
                if supported {
                    (*t.spec).keys.push(planner, k)?;
                    true
                } else {
                    false
                }
            } else {
                false
            };
            if !ok {
                let knum = nkeys + 1;
                return refused(t, AGG_REFUSE_KEY, &format!("the outer key {knum} is not one the node groups by"));
            }

            super::ops::add_target(&mut t.scan_tlist, &*e.cast())?;
            if let Some(sgc) = pgc_it.next() {
                let nf = sift_pg_base::sys::pg_sgc_nulls_first(sgc.cast());
                let sortop = sift_pg_base::sys::pg_sgc_sortop(sgc.cast());
                t.sorted &= sortop != 0;
                let (_, _, _, coll) = pg_expr_type_info(e.cast::<sift_abi::PgNode>().as_ref())?;
                let mut item = pg_lappend_int(None, (*t.spec).keys.count())?;
                item = pg_lappend_int(item.as_mut(), sortop as c_int)?;
                item = pg_lappend_int(item.as_mut(), coll as c_int)?;
                item = pg_lappend_int(item.as_mut(), c_int::from(nf))?;
                t.sort = pg_lappend(t.sort.as_mut(), item.cast())?;
            }
        }

        (*t.spec).constant_groups = (*t.spec).keys.count() == 0 && has_group && !sets;
        Ok(true)
    }
}
fn key_index_of(t: &CTwoPlan, sref: u32) -> Result<c_int, SiftError> {
    let group_position = super::ops::group_index(t.root.cast(), u64::from(sref))?;
    Ok(group_position as c_int)
}
pub fn compile_sets(t: &mut CTwoPlan) -> Result<bool, SiftError> {
    unsafe {
        let sets = sift_pg_base::sys::pg_query_grouping_sets(sift_pg_base::sys::pg_planner_parse(t.root.cast()));
        let mut masks = Vec::new();
        for set in crate::abi::pg_leaves::list_iter_ptr::<u8>(sets.cast()) {
            let n = list_len(set.cast::<PgList>().as_ref());
            let mut idxs = Vec::with_capacity(n.max(0) as usize);
            for sref in crate::abi::pg_leaves::list_iter_int(set.cast()) {
                idxs.push(key_index_of(t, sref as u32)?);
            }
            let mut mask = 0u32;
            if !{ sift_rs_two_build_set_mask(&idxs, &mut mask) } {
                return refused(t, AGG_REFUSE_KEY, "a grouping set of the outer statement is not over its keys");
            }
            masks.push(mask);
        }
        (*t.spec).sets = sift_pg_base::abi::counted::CountedArray::copy_in(
            sift_pg_base::pg::McxtRef::from_raw(ptr::null_mut()),
            &masks,
        )?;
        Ok(true)
    }
}
fn compile_agg(t: &mut CTwoPlan, a: &sift_abi::PgNode) -> Result<bool, SiftError> {
    let a = ptr::from_ref(a).cast_mut();
    unsafe {
        let mut local_aggregate = false;
        let mut is_known = false;
        let mut is_row = false;
        let mut argument_count = 0;
        let mut result_type = 0;
        let mut aggregate_kind = 0;

        crate::guard::call_host(|eb| {
            pg::sift_two_pg_agg_info(
                &mut local_aggregate,
                &mut is_known,
                &mut is_row,
                &mut argument_count,
                a.cast(),
                &mut result_type,
                &mut aggregate_kind,
                eb,
            )
        })?;
        if !local_aggregate {
            return Ok(false);
        }
        let mut g: CSiftAggCall = sift_pg_base::zero::FromZeros::new_zeroed();
        g.restype = result_type as u32;
        let nargs = argument_count as c_int;
        let mut is_gen = false;
        if is_known {
            g.kind = aggregate_kind as u32;
            if !sift_agg_two::plan_cost::two_agg_kind_shape_ok(g.kind, nargs, is_row) {
                return Ok(false);
            }
        } else {
            let mut numeric = false;
            let mut strict = false;
            let mut ordered = false;
            let mut distinct = false;
            let mut variadic = false;
            let mut name_ptr = core::ptr::null_mut();

            crate::guard::call_host(|eb| {
                pg::sift_two_pg_builtin(
                    &mut numeric,
                    &mut strict,
                    &mut ordered,
                    &mut distinct,
                    &mut variadic,
                    a.cast(),
                    &mut name_ptr,
                    eb,
                )
            })?;
            let name = (!name_ptr.is_null()).then(|| core::ffi::CStr::from_ptr(name_ptr.cast::<c_char>()));
            let ok_gen =
                sift_rs_two_is_numeric_gen_agg(numeric, name, strict, ordered, distinct, nargs, is_row, variadic);
            if !ok_gen {
                return Ok(false);
            }
            g.kind = SAGG_GEN_PG;
            is_gen = true;
        }
        let mut arg = core::ptr::null_mut();
        let mut agg_arg_input_kind = u64::from(g.kind);

        crate::guard::call_host(|eb| pg::sift_two_pg_agg_arg(a.cast(), &mut arg, &mut agg_arg_input_kind, eb))?;
        let input_kind = agg_arg_input_kind;
        g.kind = input_kind as u32;
        if !arg.is_null() {
            let (_, _, _, coll) = pg_expr_type_info(arg.cast::<sift_abi::PgNode>().as_ref())?;
            if !cell_expr_ok(t, arg.cast::<sift_abi::PgNode>().as_ref())? {
                return Ok(false);
            }
            g.arg = input_col(t, arg.cast::<sift_abi::PgNode>().as_ref())?;
            let (takes, order_ok, native) = super::ops::aggregate_support(
                g.kind,
                g.arg.typid,
                coll,
                !is_gen,
                g.kind == SAGG_MIN || g.kind == SAGG_MAX,
            )?;
            let act = sift_agg_two::plan_cost::classify_two_agg_arg(
                is_gen,
                g.kind,
                g.arg.typid,
                !is_gen && takes,
                !is_gen && order_ok,
                native,
            );
            if act == 0 {
                return Ok(false);
            }
            if act == 2 {
                let mut compiled = false;

                crate::guard::call_host(|eb| {
                    pg::sift_two_pg_genref(
                        &mut compiled,
                        (t as *mut CTwoPlan).cast(),
                        a.cast(),
                        (&raw mut g).cast(),
                        arg.cast(),
                        eb,
                    )
                })?;
                if compiled {
                    (*t.spec).calls.push(sift_pg_base::pg::McxtRef::from_raw(ptr::null_mut()), g)?;
                }
                return Ok(compiled);
            }
            if act == 3 {
                let fuse_index = super::labels::sift_two_dist_fuse_key(t, &*a.cast(), g.arg.typid)?;
                g.dist_fuse_key = fuse_index;
            }
        }
        (*t.spec).calls.push(sift_pg_base::pg::McxtRef::from_raw(ptr::null_mut()), g)?;
        Ok(true)
    }
}
pub fn compile_aggs(t: &mut CTwoPlan, exprs: Option<&PgList>) -> Result<bool, SiftError> {
    let exprs = exprs.map_or(ptr::null(), ptr::from_ref);
    unsafe {
        let all = pg_pull_vars(exprs.cast::<sift_abi::PgNode>().as_ref(), true)?;
        let mut aggs: *mut c_void = ptr::null_mut();
        let (t_aggref, t_gfunc) =
            (sift_pg_base::sys::pg_layout().t_aggref, sift_pg_base::sys::pg_layout().t_groupingfunc);
        for n in crate::abi::pg_leaves::list_iter_ptr::<u8>(all.cast()) {
            let nt = sift_pg_base::sys::pg_node_tag(n.cast());
            if (nt == t_aggref || nt == t_gfunc)
                && !pg_list_member(aggs.cast::<PgList>().as_ref(), n.cast::<sift_abi::PgNode>().as_ref())?
            {
                aggs = pg_lappend(aggs.cast::<PgList>().as_mut(), n)?.cast();
            }
        }
        let na = list_len(aggs.cast::<PgList>().as_ref());
        for (idx, n) in crate::abi::pg_leaves::list_iter_ptr::<u8>(aggs.cast()).take(na as usize).enumerate() {
            let idx = idx as i32;
            let mut in_tl = false;
            for te in crate::abi::pg_leaves::list_iter_ptr::<u8>(t.scan_tlist.cast()) {
                let target_expr = sift_pg_base::sys::pg_tle_expr(te.cast());
                if pg_equal(target_expr.cast::<sift_abi::PgNode>().as_ref(), n.cast::<sift_abi::PgNode>().as_ref())? {
                    in_tl = true;
                    break;
                }
            }
            if in_tl {
                continue;
            }
            let ok = if sift_pg_base::sys::pg_node_tag(n.cast()) == t_aggref {
                compile_agg(t, &*n.cast())?
            } else {
                super::ops_exec::compile_grouping(t, &*n.cast())?
            };
            if !ok {
                let num = idx + 1;
                return refused(
                    t,
                    AGG_REFUSE_AGGREGATE,
                    &format!("the outer aggregate {num} is not one the node folds the cells into"),
                );
            }
            super::ops::add_target(&mut t.scan_tlist, &*n.cast())?;
        }
        Ok(true)
    }
}
