use crate::abi::pg_leaves::{list_len, list_nth_i32, list_nth_ptr};
use crate::abi::spec::CSiftAggCall;
use crate::c::{sift_host_alloc, sift_host_realloc};
use crate::shared::exec_vexpr_expr_str::CSiftAggCol;
use crate::shared::externs as pg;
use crate::two::abi::{
    CTwoArm, CTwoPlan, SIFT_AGG_MAX_KEYS, pg_bms_add_member, pg_bms_free, pg_bms_is_member,
    pg_equal, pg_expr_type_info, pg_lappend, pg_lappend_int, pg_list_member, pg_pull_vars,
};
use crate::two::disjoint::two_row_id;
use crate::two::plan_exports::{
    SiftRsTwoIsNumericGenAggArgs, sift_rs_two_build_set_mask, sift_rs_two_is_numeric_gen_agg,
};
use crate::two::spine::two_side;
use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::agg::{SAGG_GEN_PG, SAGG_MAX, SAGG_MIN};
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_pg_base::abi::consts::{AGG_REFUSE_AGGREGATE, AGG_REFUSE_KEY, SIFT_AGG_SCALE_DATUM};
pub const AGG_REFUSE_TWO_ARMS: u32 = 13;
unsafe fn pg_strdup_msg(s: &str, eb: *mut SiftErrBuf) -> Result<*mut c_char, SiftStatus> {
    let raw =
        unsafe { sift_host_alloc(ptr::null_mut(), ptr::null_mut(), s.len() + 1, 0, false, eb) };
    if raw.is_null() {
        return Err(SiftStatus::ErrOom);
    }
    unsafe {
        sift_pg_base::guard::write_cstr(raw.cast::<u8>(), s.as_ref());
    }
    Ok(raw.cast::<c_char>())
}
pub unsafe fn refused(
    t: &mut CTwoPlan,
    code: u32,
    msg: &str,
    eb: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    if t.why.is_null() {
        t.why_code = code;
        t.why = unsafe { pg_strdup_msg(msg, eb) }?;
    }
    Ok(false)
}
pub unsafe fn two_phvs(
    n: *mut c_void,
    t: &mut CTwoPlan,
    eb: *mut SiftErrBuf,
) -> Result<*mut c_void, SiftStatus> {
    let mut rewritten = core::ptr::null_mut();
    unsafe {
        super::abi::check(pg::sift_two_pg_replace(
            n.cast(),
            (t as *mut CTwoPlan).cast(),
            &mut rewritten,
            eb,
        ))
    }?;
    Ok(rewritten.cast())
}
unsafe fn add_arm(
    t: &mut CTwoPlan,
    rel: *mut sift_abi::HostRelOptInfo,
    vars: *mut sift_abi::PgList,
    eb: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    unsafe {
        let mut usable_value = false;
        let mut is_sift = false;
        let mut subroot = core::ptr::null_mut();
        let mut path = core::ptr::null_mut();
        let mut f = 0;
        {
            super::abi::check(pg::sift_two_pg_subquery(
                &mut usable_value,
                &mut is_sift,
                rel.cast(),
                &mut subroot,
                &mut path,
                &mut f,
                eb,
            ))
        }?;
        let arm_no = t.narms + 1;
        if !usable_value {
            return {
                refused(
                    t,
                    AGG_REFUSE_TWO_ARMS,
                    &format!("arm {arm_no} is not a sub-select the outer statement reads alone"),
                    eb,
                )
            };
        }
        let shape = sift_agg_two::plan_cost::check_arm_query_shape(
            sift_agg_two::plan_cost::CheckArmQueryShapeArgs {
                has_group_clause: (f & 1) != 0,
                has_aggs: (f & 2) != 0,
                has_grouping_sets: (f & 4) != 0,
                has_distinct: (f & 8) != 0,
                has_window_funcs: (f & 16) != 0,
                has_target_srfs: (f & 32) != 0,
                has_set_ops: (f & 64) != 0,
                has_limit_count: (f & 128) != 0,
                has_offset_zero_fence: (f & 256) != 0,
                has_sort_clause: (f & 512) != 0,
            },
        );
        if shape == 1 {
            return {
                refused(
                    t,
                    AGG_REFUSE_TWO_ARMS,
                    &format!(
                        "arm {arm_no} is not an aggregate (it has DISTINCT, windows, grouping sets or no GROUP BY)"
                    ),
                    eb,
                )
            };
        }
        if shape == 2 {
            return {
                refused(
                    t,
                    AGG_REFUSE_TWO_ARMS,
                    &format!("arm {arm_no} has an OFFSET 0 optimization fence"),
                    eb,
                )
            };
        }
        if shape == 3 {
            return {
                refused(
                    t,
                    AGG_REFUSE_TWO_ARMS,
                    &format!("arm {arm_no} has LIMIT without ORDER BY"),
                    eb,
                )
            };
        }
        let sub = subroot;
        if path.is_null() {
            return {
                refused(
                    t,
                    AGG_REFUSE_TWO_ARMS,
                    &format!("arm {arm_no} has no usable aggregate path"),
                    eb,
                )
            };
        }
        if is_sift {
            t.candidate = true;
        }
        let id = { two_row_id(sub.cast(), eb) }?;
        let nv = list_len(vars);
        let mut cols: *mut sift_abi::PgList = ptr::null_mut();
        for i in 0..nv {
            let mut tle_target_expr = core::ptr::null_mut();
            {
                super::abi::check(pg::sift_two_pg_tle(
                    sub.cast(),
                    (list_nth_ptr(vars, i)).cast(),
                    &mut tle_target_expr,
                    eb,
                ))
            }?;
            let target_expr = tle_target_expr;
            if target_expr.is_null() {
                return {
                    refused(
                        t,
                        AGG_REFUSE_TWO_ARMS,
                        &format!(
                            "arm {arm_no} is not a sub-select the outer statement reads alone"
                        ),
                        eb,
                    )
                };
            }
            cols = {
                let target_expr = tle_target_expr;
                pg_lappend(cols, target_expr.cast(), eb)
            }?;
        }
        let scan_path = {
            super::ops::subquery_path(
                t.root,
                rel,
                path.cast(),
                sub.cast(),
                vars,
                i64::from(t.ncols),
            )
            .map_err(|e| crate::guard::write_error(eb, &e))
        }?;
        if t.narms == t.arm_capacity {
            t.arm_capacity = (t.arm_capacity * 2).max(1);
            let bytes = (t.arm_capacity as usize) * size_of::<CTwoArm>();
            let raw = if t.arm.is_null() {
                sift_host_alloc(ptr::null_mut(), ptr::null_mut(), bytes, 0, false, eb)
            } else {
                sift_host_realloc(t.arm.cast(), ptr::null_mut(), bytes, eb)
            };
            if raw.is_null() {
                return Err(SiftStatus::ErrOom);
            }
            t.arm = raw.cast::<CTwoArm>();
        }
        {
            *t.arm.add(t.narms as usize) = CTwoArm {
                rel: rel.cast(),
                sub: sub.cast(),
                cols,
                id: id.cast(),
                path: scan_path.cast(),
            };
        }
        t.narms += 1;
        Ok(true)
    }
}
unsafe fn collect_arms(
    t: &mut CTwoPlan,
    parent_rti: u32,
    parent_vars: *mut c_void,
    visited: &mut *mut sift_abi::PgBitmapset,
    eb: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    unsafe {
        if pg_bms_is_member(parent_rti as c_int, *visited) {
            return {
                refused(
                    t,
                    AGG_REFUSE_TWO_ARMS,
                    "the UNION ALL arms contain a cycle",
                    eb,
                )
            };
        }
        *visited = { pg_bms_add_member(*visited, parent_rti as c_int, eb) }?;
        let mut arl = core::ptr::null_mut();
        { super::abi::check(pg::sift_two_pg_append_list(t.root.cast(), &mut arl)) }?;
        let n = list_len(arl.cast());
        let mut found = false;
        for i in 0..n {
            let ai = list_nth_ptr(arl.cast(), i);
            let mut parent_matches = false;
            let mut valid_child = false;
            let mut inherited = false;
            let mut child = core::ptr::null_mut();
            let mut child_vars = core::ptr::null_mut();
            let mut child_index = 0;
            {
                super::abi::check(pg::sift_two_pg_append(
                    &mut parent_matches,
                    &mut valid_child,
                    &mut inherited,
                    i64::from(t.ncols),
                    t.root.cast(),
                    ai.cast(),
                    parent_vars.cast(),
                    &mut child,
                    &mut child_vars,
                    u64::from(parent_rti),
                    &mut child_index,
                    eb,
                ))
            }?;
            if !parent_matches {
                continue;
            }
            found = true;
            if !valid_child {
                let arm_no = t.narms + 1;
                return {
                    refused(
                        t,
                        AGG_REFUSE_TWO_ARMS,
                        &format!(
                            "arm {arm_no} is not a sub-select the outer statement reads alone"
                        ),
                        eb,
                    )
                };
            }
            let child_rti = child_index as u32;
            if inherited {
                if !{ collect_arms(t, child_rti, child_vars.cast(), visited, eb) }? {
                    return Ok(false);
                }
            } else if !{ add_arm(t, child.cast(), child_vars.cast(), eb) }? {
                return Ok(false);
            }
        }
        Ok(found && t.narms > 0)
    }
}
pub unsafe fn arms_of(t: &mut CTwoPlan, eb: *mut SiftErrBuf) -> Result<bool, SiftStatus> {
    unsafe {
        let mut inherited = false;
        let mut column_count = 0;
        let mut arm_vars = core::ptr::null_mut();
        {
            super::abi::check(pg::sift_two_pg_columns(
                &mut inherited,
                &mut column_count,
                t.root.cast(),
                t.rel.cast(),
                &mut arm_vars,
                u64::from(t.srti),
                eb,
            ))
        }?;
        t.ncols = column_count as c_int;
        if !inherited {
            return Ok({ add_arm(t, t.rel, arm_vars.cast(), eb) }? && t.candidate);
        }
        let mut visited = ptr::null_mut();
        let found = { collect_arms(t, t.srti, ptr::null_mut(), &mut visited, eb) }?;
        {
            pg_bms_free(visited)
        };
        Ok(found && t.candidate)
    }
}
unsafe fn input_of(
    t: &mut CTwoPlan,
    e: *mut c_void,
    eb: *mut SiftErrBuf,
) -> Result<c_int, SiftStatus> {
    unsafe {
        let e2 = { two_phvs(e, t, eb) }?;
        let n = list_len(t.inputs);
        for i in 0..n {
            let inp = list_nth_ptr(t.inputs, i);
            if { pg_equal(inp, e2.cast_const().cast(), eb) }? {
                return Ok(i + 1);
            }
        }
        t.inputs = { pg_lappend(t.inputs, e2.cast(), eb) }?;
        Ok(list_len(t.inputs))
    }
}
unsafe fn cell_expr_ok(
    t: &mut CTwoPlan,
    e: *mut c_void,
    eb: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    unsafe {
        let e2 = { two_phvs(e, t, eb) }?;
        let mut valid = false;
        { super::abi::check(pg::sift_two_pg_independent(&mut valid, e2.cast(), eb)) }?;
        if !valid {
            return Ok(false);
        }
        let vars = { pg_pull_vars(e2.cast_const().cast(), false, eb) }?;
        let n = list_len(vars);
        for i in 0..n {
            if { two_side(t, list_nth_ptr(vars, i).cast(), eb) }? < 0 {
                return Ok(false);
            }
        }
        Ok(true)
    }
}
unsafe fn input_col(
    t: &mut CTwoPlan,
    e: *mut c_void,
    eb: *mut SiftErrBuf,
) -> Result<CSiftAggCol, SiftStatus> {
    unsafe {
        let e2 = { two_phvs(e, t, eb) }?;
        let (_, typid, _, collid) = { pg_expr_type_info(e2.cast_const().cast(), eb) }?;
        let native = crate::host::sift_agg_type_native(typid);
        let attno = { input_of(t, e2, eb) }?;
        let mut col: CSiftAggCol = { core::mem::zeroed() };
        col.attno = attno;
        col.typid = typid;
        col.scale = if native { 0 } else { SIFT_AGG_SCALE_DATUM };
        col.collid = collid;
        Ok(col)
    }
}
pub unsafe fn compile_keys(t: &mut CTwoPlan, eb: *mut SiftErrBuf) -> Result<bool, SiftStatus> {
    unsafe {
        let mut sets = false;
        let mut has_sort = false;
        let mut has_group = false;
        let mut pgc = core::ptr::null_mut();
        {
            super::abi::check(pg::sift_two_pg_grouping(
                &mut sets,
                &mut has_sort,
                &mut has_group,
                t.root.cast(),
                &mut pgc,
            ))
        }?;
        let nge = list_len(t.group_exprs);
        let key_raw = {
            sift_host_alloc(
                ptr::null_mut(),
                ptr::null_mut(),
                (nge.max(1) as usize) * size_of::<CSiftAggCol>(),
                0,
                true,
                eb,
            )
        };
        if key_raw.is_null() {
            return Err(SiftStatus::ErrOom);
        }
        {
            (*t.spec).key = key_raw.cast::<CSiftAggCol>()
        };
        t.sorted = !sets && has_sort;
        let npgc = list_len(pgc.cast());
        for idx in 0..nge {
            let e = list_nth_ptr(t.group_exprs, idx);
            let mut non_null_constant = false;
            { super::abi::check(pg::sift_two_pg_constant(&mut non_null_constant, e.cast())) }?;
            if non_null_constant && !sets {
                continue;
            }
            let nkeys = { (*t.spec).nkeys };
            let ok = if (nkeys as usize) < SIFT_AGG_MAX_KEYS && { cell_expr_ok(t, e.cast(), eb) }? {
                let k = { input_col(t, e.cast(), eb) }?;
                let supported = {
                    super::ops::key_supported(k.typid, k.collid, k.scale as i16)
                        .map_err(|e| crate::guard::write_error(eb, &e))
                }?;
                if supported {
                    {
                        *(*t.spec).key.add(nkeys as usize) = k
                    };
                    true
                } else {
                    false
                }
            } else {
                false
            };
            if !ok {
                let knum = nkeys + 1;
                return {
                    refused(
                        t,
                        AGG_REFUSE_KEY,
                        &format!("the outer key {knum} is not one the node groups by"),
                        eb,
                    )
                };
            }
            {
                (*t.spec).nkeys += 1
            };
            {
                super::ops::add_target(&mut t.scan_tlist, e.cast())
                    .map_err(|e| crate::guard::write_error(eb, &e))
            }?;
            if idx < npgc {
                let sgc = list_nth_ptr(pgc.cast(), idx);
                let mut nf = false;
                let mut sort_operator = 0;
                {
                    super::abi::check(pg::sift_two_pg_sort(
                        &mut nf,
                        sgc.cast(),
                        &mut sort_operator,
                    ))
                }?;
                let sortop = sort_operator as u32;
                t.sorted &= sortop != 0;
                let (_, _, _, coll) = { pg_expr_type_info(e, eb) }?;
                let mut item = { pg_lappend_int(ptr::null_mut(), (*t.spec).nkeys, eb) }?;
                item = { pg_lappend_int(item, sortop as c_int, eb) }?;
                item = { pg_lappend_int(item, coll as c_int, eb) }?;
                item = { pg_lappend_int(item, c_int::from(nf), eb) }?;
                t.sort = ({ pg_lappend(t.sort.cast(), item.cast(), eb) }?).cast();
            }
        }
        {
            (*t.spec).constant_groups = (*t.spec).nkeys == 0 && has_group && !sets
        };
        Ok(true)
    }
}
unsafe fn key_index_of(t: &CTwoPlan, sref: u32, eb: *mut SiftErrBuf) -> Result<c_int, SiftStatus> {
    let group_position = unsafe {
        super::ops::group_index(t.root.cast(), u64::from(sref))
            .map_err(|e| crate::guard::write_error(eb, &e))
    }?;
    Ok(group_position as c_int)
}
pub unsafe fn compile_sets(t: &mut CTwoPlan, eb: *mut SiftErrBuf) -> Result<bool, SiftStatus> {
    unsafe {
        let mut sets = core::ptr::null_mut();
        { super::abi::check(pg::sift_two_pg_grouping_sets(t.root.cast(), &mut sets)) }?;
        let nsets = list_len(sets.cast());
        let raw = {
            sift_host_alloc(
                ptr::null_mut(),
                ptr::null_mut(),
                (nsets.max(1) as usize) * size_of::<u32>(),
                0,
                false,
                eb,
            )
        };
        if raw.is_null() {
            return Err(SiftStatus::ErrOom);
        }
        {
            (*t.spec).set_mask = raw.cast::<u32>()
        };
        for i in 0..nsets {
            let set = list_nth_ptr(sets.cast(), i);
            let n = list_len(set.cast());
            let mut idxs = Vec::with_capacity(n.max(0) as usize);
            for j in 0..n {
                let sref = list_nth_i32(set.cast(), j) as u32;
                idxs.push({ key_index_of(t, sref, eb) }?);
            }
            let mut mask = 0u32;
            if !{ sift_rs_two_build_set_mask(&idxs, &mut mask) } {
                return {
                    refused(
                        t,
                        AGG_REFUSE_KEY,
                        "a grouping set of the outer statement is not over its keys",
                        eb,
                    )
                };
            }
            {
                let at = (*t.spec).nsets as usize;
                *(*t.spec).set_mask.add(at) = mask;
                (*t.spec).nsets += 1;
            }
        }
        Ok(true)
    }
}
unsafe fn compile_agg(
    t: &mut CTwoPlan,
    a: *mut c_void,
    eb: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    unsafe {
        let mut local_aggregate = false;
        let mut is_known = false;
        let mut is_row = false;
        let mut argument_count = 0;
        let mut result_type = 0;
        let mut aggregate_kind = 0;
        {
            super::abi::check(pg::sift_two_pg_agg_info(
                &mut local_aggregate,
                &mut is_known,
                &mut is_row,
                &mut argument_count,
                a.cast(),
                &mut result_type,
                &mut aggregate_kind,
                eb,
            ))
        }?;
        if !local_aggregate {
            return Ok(false);
        }
        let mut g: CSiftAggCall = { core::mem::zeroed() };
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
            {
                super::abi::check(pg::sift_two_pg_builtin(
                    &mut numeric,
                    &mut strict,
                    &mut ordered,
                    &mut distinct,
                    &mut variadic,
                    a.cast(),
                    &mut name_ptr,
                    eb,
                ))
            }?;
            let ok_gen = {
                sift_rs_two_is_numeric_gen_agg(SiftRsTwoIsNumericGenAggArgs {
                    in_pg_catalog: numeric,
                    name: name_ptr.cast::<c_char>().cast_const(),
                    has_order: strict,
                    is_normal_kind: ordered,
                    is_variadic: distinct,
                    nargs,
                    arg_is_row: is_row,
                    has_distinct: variadic,
                })
            };
            if !ok_gen {
                return Ok(false);
            }
            g.kind = SAGG_GEN_PG;
            is_gen = true;
        }
        let mut arg = core::ptr::null_mut();
        let mut agg_arg_input_kind = u64::from(g.kind);
        {
            super::abi::check(pg::sift_two_pg_agg_arg(
                a.cast(),
                &mut arg,
                &mut agg_arg_input_kind,
                eb,
            ))
        }?;
        let input_kind = agg_arg_input_kind;
        g.kind = input_kind as u32;
        if !arg.is_null() {
            let (_, _, _, coll) = { pg_expr_type_info(arg.cast(), eb) }?;
            if !{ cell_expr_ok(t, arg.cast(), eb) }? {
                return Ok(false);
            }
            g.arg = { input_col(t, arg.cast(), eb) }?;
            let (takes, order_ok, native) = {
                super::ops::aggregate_support(
                    g.kind,
                    g.arg.typid,
                    coll,
                    !is_gen,
                    g.kind == SAGG_MIN || g.kind == SAGG_MAX,
                )
                .map_err(|e| crate::guard::write_error(eb, &e))
            }?;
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
                {
                    super::abi::check(pg::sift_two_pg_genref(
                        &mut compiled,
                        (t as *mut CTwoPlan).cast(),
                        a.cast(),
                        (&raw mut g).cast(),
                        arg.cast(),
                        eb,
                    ))
                }?;
                return Ok(compiled);
            }
            if act == 3 {
                let fuse_index = {
                    super::labels::sift_two_dist_fuse_key(t, a.cast(), g.arg.typid)
                        .map_err(|e| crate::guard::write_error(eb, &e))
                }?;
                g.dist_fuse_key = fuse_index;
            }
        }
        {
            let at = (*t.spec).naggs as usize;
            *(*t.spec).agg.add(at) = g;
            (*t.spec).naggs += 1;
        }
        Ok(true)
    }
}
pub unsafe fn compile_aggs(
    t: &mut CTwoPlan,
    exprs: *mut sift_abi::PgList,
    eb: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    unsafe {
        let all = { pg_pull_vars(exprs.cast(), true, eb) }?;
        let nall = list_len(all);
        let mut aggs: *mut c_void = ptr::null_mut();
        for i in 0..nall {
            let n = list_nth_ptr(all, i);
            let mut tag = 0;
            { super::abi::check(pg::sift_two_pg_kind(&mut tag, n.cast())) }?;
            if (tag == 1 || tag == 2) && !{ pg_list_member(aggs.cast(), n, eb) }? {
                aggs = { pg_lappend(aggs.cast(), n, eb) }?.cast();
            }
        }
        let na = list_len(aggs.cast());
        let agg_raw = {
            sift_host_alloc(
                ptr::null_mut(),
                ptr::null_mut(),
                (na.max(1) as usize) * size_of::<CSiftAggCall>(),
                0,
                true,
                eb,
            )
        };
        let fn_sz = { super::ops::SIFT_AGG_FUNC_SIZE };
        let func_raw = {
            sift_host_alloc(
                ptr::null_mut(),
                ptr::null_mut(),
                (na.max(1) as usize) * fn_sz,
                0,
                true,
                eb,
            )
        };
        if agg_raw.is_null() || func_raw.is_null() {
            return Err(SiftStatus::ErrOom);
        }
        {
            (*t.spec).agg = agg_raw.cast::<CSiftAggCall>();
            (*t.spec).func = func_raw.cast();
        }
        for idx in 0..na {
            let n = list_nth_ptr(aggs.cast(), idx);
            let mut in_tl = false;
            let ntl = list_len(t.scan_tlist);
            for k in 0..ntl {
                let te = list_nth_ptr(t.scan_tlist, k);
                let mut target_expr = core::ptr::null_mut();
                { super::abi::check(pg::sift_two_pg_target(te.cast(), &mut target_expr)) }?;
                if { pg_equal(target_expr.cast_const().cast(), n, eb) }? {
                    in_tl = true;
                    break;
                }
            }
            if in_tl {
                continue;
            }
            let mut node_kind = 0;
            { super::abi::check(pg::sift_two_pg_kind(&mut node_kind, n.cast())) }?;
            let ok = if node_kind == 1 {
                { compile_agg(t, n.cast(), eb) }?
            } else {
                let compiled = {
                    super::ops_exec::compile_grouping(core::ptr::from_mut(t).cast(), n)
                        .map_err(|e| crate::guard::write_error(eb, &e))
                }?;
                compiled
            };
            if !ok {
                let num = idx + 1;
                return {
                    refused(
                        t,
                        AGG_REFUSE_AGGREGATE,
                        &format!(
                            "the outer aggregate {num} is not one the node folds the cells into"
                        ),
                        eb,
                    )
                };
            }
            {
                super::ops::add_target(&mut t.scan_tlist, n.cast())
                    .map_err(|e| crate::guard::write_error(eb, &e))
            }?;
        }
        Ok(true)
    }
}
