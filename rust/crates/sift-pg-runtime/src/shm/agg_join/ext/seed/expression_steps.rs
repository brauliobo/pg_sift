use super::*;
use sift_pg_agg_plan::plan::join::pg::u64_p;
pub fn cb_walk_subplan_may_vary(ctx: *mut u8, n: u64) -> Result<bool, SiftError> {
    if n == 0 {
        return Ok(false);
    }
    pg_cfi(false)?;
    let tag = pg_node_tag((n as usize as *mut u8).cast())?;
    if matches!(tag, 36..=38) {
        return Ok(false);
    }
    let w = unsafe { &mut *ctx.cast::<RescanWalk>() };
    if tag == 3 {
        let pkind = (join_host::structs::parameter(n, ptr::null_mut())?[0] & 0xffff_ffff) as u32;
        if pkind == 1
            && (w.depth == 0
                || join_host::ext::tail::initplan_of(
                    w.root.cast(),
                    (n as usize as *mut u8).cast(),
                )?
                .is_null())
        {
            return Ok(true);
        }
    }
    if tag == 8 {
        pg_cfi(true)?;
        let plan_id = join_host::subplan_plan_id((n as usize as *mut u8).cast())? as usize;
        let glob = join_host::structs::planner_costs(w.root.cast())?[3];
        if glob == 0 || plan_id < 1 {
            return Ok(true);
        }
        let subroots = join_host::complex::tail::planned_subplans(w.root.cast())?.0;
        if plan_id > list_len(subroots.cast())? {
            return Ok(true);
        }
        let sub = list_nth(subroots.cast(), plan_id - 1)?.cast::<c_void>();
        if sub.is_null() {
            return Ok(true);
        }
        let sr0 = join_host::structs::planner(sub.cast())?;
        let sr4 = join_host::structs::planner_params(sub.cast())?;
        let parse = sr0[0];
        if parse == 0 {
            return Ok(true);
        }
        let q0 = join_host::structs::query_flags(parse)?;
        if (q0[0] & 0xff) != 1
            || ((q0[0] >> 12) & 1) != 0
            || ((q0[0] >> 14) & 1) != 0
            || sr4[1] != 0
            || join_host::volatile(parse)? != 0
            || join_host::ext::planned_query_has_outer_refs(sub.cast())? != 0
        {
            return Ok(true);
        }
        let prev = w.root;
        w.root = sub.cast();
        w.depth += 1;
        let r = cb_walk_subplan_may_vary(ctx, parse)? || cb_walk_subplan_may_vary(ctx, sr4[2])?;
        w.depth -= 1;
        w.root = prev;
        return Ok(r || join_host::mutate(n, ptr::from_mut(w).cast(), 1, &[])?[0] != 0);
    }
    if tag == 33 {
        Ok(join_host::mutate(n, ptr::from_mut(w).cast(), 2, &[])?[0] != 0)
    } else {
        Ok(join_host::mutate(n, ptr::from_mut(w).cast(), 1, &[])?[0] != 0)
    }
}
pub fn cb_mutate_strip_covered(ctx: *mut sift_abi::PgNode, n: u64) -> Result<u64, SiftError> {
    if n == 0 {
        return Ok(0);
    }
    let c = unsafe { &*ctx.cast::<CoveredArmCtx>() };
    if pg_node_tag((n as usize as *mut u8).cast())? == 16
        && sift_col_api::agg_join::empty_reads::arm_case_covered(
            &HOST,
            u64_p(c.root),
            n,
            u64_p(c.rcx),
        )?
    {
        let cx = join_host::structs::case_expr((n as usize as *mut u8).cast())?;
        let casetype = cx[3] as u32;
        let casecollid = (cx[3] >> 32) as u32;
        let (_, typmod, _) = pg_expr_type_mod_coll((n as usize as *mut u8).cast())?;
        return join_host::complex::set_param_paramkind_fields(
            u64::from(casetype),
            typmod as u32 as u64,
            u64::from(casecollid),
        )
        .map(|out| u64_p(out[0]));
    }
    join_host::mutate(n, ctx.cast(), 0, &[]).map(|out| out[0])
}
pub(super) fn values_cell_const(row: *mut u8, att: i32) -> Result<*mut u8, SiftError> {
    if att < 1 || (att as usize) > list_len(row.cast())? {
        return Ok(ptr::null_mut());
    }
    let mut cell = list_nth(row.cast(), (att - 1) as usize)?.cast::<c_void>();
    while pg_node_tag(cell.cast())? == 6 {
        cell = (join_host::relabeltype_arg(cell.cast())? as usize as *mut u8).cast();
    }
    Ok(if pg_node_tag(cell.cast())? == 2 {
        cell.cast()
    } else {
        ptr::null_mut::<c_void>().cast()
    })
}
pub fn cb_mutate_subst_values(ctx: *mut sift_abi::PgNode, n: u64) -> Result<u64, SiftError> {
    let c = unsafe { &mut *ctx.cast::<ValuesSubstCtx>() };
    if n == 0 || !c.ok {
        return Ok(0);
    }
    if pg_node_tag((n as usize as *mut u8).cast())? == 1 {
        let (varno, varattno, _, varlevelsup, _, _, _) =
            pg_var_info((n as usize as *mut u8).cast())?;
        if varlevelsup != 0 || varno != c.rti {
            c.ok = false;
            return Ok(0);
        }
        let cell = values_cell_const(c.row.cast(), i32::from(varattno))?;
        if cell.is_null() {
            c.ok = false;
            return Ok(0);
        }
        return pg_copy_object(cell.cast());
    }
    join_host::mutate(n, ptr::from_mut(c).cast(), 0, &[]).map(|out| out[0])
}
