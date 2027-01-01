use super::*;
use crate::plan::join::pg::{ExprMutate, ExprWalk, p_u64, u64_p};
use sift_pg_base::pg::borrow::PgRef;
impl ExprWalk for RescanWalk {
    fn step(&mut self, n: u64) -> Result<bool, SiftError> {
        if n == 0 {
            return Ok(false);
        }
        pg_cfi(false)?;
        let tag = pg_node_tag(p_u64(n))?;
        if matches!(tag, 36..=38) {
            return Ok(false);
        }
        let w = self;
        if tag == 3 {
            let pkind = (join_host::structs::parameter(n, None)?[0] & 0xffff_ffff) as u32;
            if pkind == 1
                && (w.depth == 0
                    || unsafe {
                        sift_pg_base::pg::pg_try_call(|| {
                            crate::ile::safety::initplan_of(
                                PgRef::from_raw(w.root.cast()),
                                PgRef::from_raw(p_u64::<sift_abi::PgNode>(n).cast()),
                            )
                        })
                    }?
                    .is_null())
            {
                return Ok(true);
            }
        }
        if tag == 8 {
            pg_cfi(true)?;
            let plan_id = join_host::subplan_plan_id(p_u64(n))? as usize;
            let glob = join_host::structs::planner_costs(w.root.cast())?[3];
            if glob == 0 || plan_id < 1 {
                return Ok(true);
            }
            let subroots = join_host::complex::tail::planned_subplans(w.root.cast())?.0;
            let Some(sub) = (unsafe { sift_pg_base::sys::pg_list_nth_ptr::<c_void>(subroots.cast(), plan_id - 1) })
            else {
                return Ok(true);
            };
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
                || crate::ile::safety::planned_query_has_outer_refs_impl(sub.cast())?
            {
                return Ok(true);
            }
            let prev = w.root;
            w.root = sub.cast();
            w.depth += 1;
            let r = w.step(parse)? || w.step(sr4[2])?;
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
}
impl ExprMutate for CoveredArmCtx {
    fn step(&mut self, n: u64) -> Result<u64, SiftError> {
        if n == 0 {
            return Ok(0);
        }
        let c = self;
        if pg_node_tag(p_u64(n))? == 16
            && sift_col_api::agg_join::empty_reads::arm_case_covered(&HOST, u64_p(c.root), n, u64_p(c.rcx))?
        {
            let cx = join_host::structs::case_expr(p_u64(n))?;
            let casetype = cx[3] as u32;
            let casecollid = (cx[3] >> 32) as u32;
            let (_, typmod, _) = pg_expr_type_mod_coll(p_u64(n))?;
            return join_host::complex::set_param_paramkind_fields(
                u64::from(casetype),
                typmod as u32 as u64,
                u64::from(casecollid),
            )
            .map(|out| u64_p(out[0]));
        }
        join_host::mutate(n, ptr::from_mut(c).cast(), 0, &[]).map(|out| out[0])
    }
}
pub(super) fn values_cell_const(
    row: sift_pg_base::pg::borrow::PgListRef<'_, sift_pg_sys::pg::Node>,
    att: i32,
) -> Result<*mut u8, SiftError> {
    if att < 1 {
        return Ok(ptr::null_mut());
    }
    let Some(Some(cell_ref)) = row.iter().nth((att - 1) as usize) else {
        return Ok(ptr::null_mut());
    };
    let mut cell: *mut c_void = cell_ref.as_ptr().cast();
    while pg_node_tag(cell.cast())? == 6 {
        cell = p_u64(join_host::relabeltype_arg(cell.cast())?);
    }
    Ok(if pg_node_tag(cell.cast())? == 2 { cell.cast() } else { ptr::null_mut::<c_void>().cast() })
}
impl ExprMutate for ValuesSubstCtx {
    fn step(&mut self, n: u64) -> Result<u64, SiftError> {
        let c = self;
        if n == 0 || !c.ok {
            return Ok(0);
        }
        if pg_node_tag(p_u64(n))? == 1 {
            let (varno, varattno, _, varlevelsup, _, _, _) = pg_var_info(p_u64(n))?;
            if varlevelsup != 0 || varno != c.rti {
                c.ok = false;
                return Ok(0);
            }
            let row = unsafe { sift_pg_base::pg::borrow::PgListRef::from_raw(c.row.cast()) };
            let cell = values_cell_const(row, i32::from(varattno))?;
            if cell.is_null() {
                c.ok = false;
                return Ok(0);
            }
            return pg_copy_object(cell.cast());
        }
        join_host::mutate(n, ptr::from_mut(c).cast(), 0, &[]).map(|out| out[0])
    }
}
