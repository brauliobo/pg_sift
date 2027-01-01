#![cfg(feature = "host-pg")]
use crate::plan::expr::compile::strip_zero_interval;
use crate::plan::expr::lower::sift_agg_vexpr_quals;
use crate::plan::host::client::{arr_rw, fd_addr, fd_set, field_pointer};
use crate::plan::host::fields::*;
use crate::plan::host::{inspect, pg, snapshot};
use crate::plan::scope::col_keys::sift_keymap_type;
use core::ptr;
use sift_abi::PgNode;
use sift_host::SiftError;
use sift_pg_agg_abi::externs::{FunctionCall1Coll, FunctionCall2Coll};
use sift_pg_base::pg::pg_try_call;
pub fn scope_catalog(a: &mut crate::plan::host::operations::ApScopeCatalog) -> Result<bool, SiftError> {
    let sub = a.action;
    let v0 = a.lookup;
    let v1 = a.flags;
    let [p0, p1] = [a.object, a.descriptor.cast()];
    let in_u = |i: usize| -> *mut PgNode {
        if a.context.is_null() { ptr::null_mut() } else { unsafe { *a.context.cast::<*mut PgNode>().add(i) } }
    };
    if sub == 3 && (a.kind == 7 || a.kind == 8) {
        a.action = if a.kind == 7 {
            unsafe {
                pg_try_call(|| {
                    (FunctionCall1Coll((in_u(0)).cast(), ((in_u(1)) as usize as u64) as u32, (in_u(2)) as usize as u64))
                        as u64
                })
            }?
        } else {
            unsafe {
                pg_try_call(|| {
                    (FunctionCall2Coll(
                        (in_u(0)).cast(),
                        ((in_u(1)) as usize as u64) as u32,
                        (in_u(2)) as usize as u64,
                        (in_u(3)) as usize as u64,
                    )) as u64
                })
            }?
        };
        return Ok(true);
    }
    if sub == 6 && a.kind == 6 && matches!(v1, 32 | 33 | 37 | 40 | 41 | 45 | 50) {
        a.action = match v1 {
            32 => u64::from(sift_keymap_type(v0 as u32)),
            33 => u64::from(crate::plan::scope::dim_compose::dimension_groups::expr_hashable_det(crate::pg::opt_abi(
                crate::pg::planner_node::<sift_pg_sys::Node>(&p0.cast()),
            ))?),
            37 => u64::from(crate::ile::safety::rel_security_ok_impl(
                crate::pg::required_node(&p0.cast())?,
                crate::pg::planner_node(&p1.cast()),
            )?),
            40 => u64::from(crate::ile::safety::planned_dim_may_raise_impl(
                crate::pg::required_node(&p0.cast())?,
                crate::pg::planner_node(&p1.cast()),
            )?),
            41 => u64::from(crate::ile::safety::planned_query_may_raise_impl(crate::pg::required_node(&p0.cast())?)?),
            45 => u64::from(crate::ile::safety::rinfos_may_raise_impl(crate::pg::planner_list(&p0.cast()))?),
            _ => strip_zero_interval(p0.cast())? as usize as u64,
        };
        return Ok(true);
    }
    Ok(false)
}
pub fn star_plan(a: &mut crate::plan::host::operations::ApStarPlan) -> Result<bool, SiftError> {
    if a.action == 3 && a.kind == 3 {
        let cx = if a.plan.is_null() {
            let g0 = snapshot::planner_settings();
            g0.current_context
        } else {
            a.plan.cast()
        };
        let ok = a.input.is_null()
            || unsafe {
                pg_try_call(|| {
                    u64::from(sift_agg_vexpr_quals(
                        cx.cast(),
                        a.input.cast(),
                        (a.value) as u32,
                        a.target.cast(),
                        a.expression.cast(),
                        (fd_addr(a.relation.cast(), FD_SIFTAGGSPLITQUALS_MACHINE)).cast(),
                    ))
                })
            }? != 0;
        fd_set(a.relation.cast(), FD_SIFTAGGSPLITQUALS_HAS_MACHINE, u64::from(!a.input.is_null()));
        a.action = u64::from(ok);
        return Ok(true);
    }
    if a.action == 4 && a.kind >= 0 && !a.plan.is_null() {
        let opf =
            arr_rw(field_pointer(a.plan.cast_const().cast(), FD_RELATIONDATA_RD_OPFAMILY), 4, a.kind as u64, false, 0);
        let s = pg::operator_strategy(a.value, opf)?;
        let relation_attr = inspect::relation_attr(a.plan.cast_const().cast(), a.kind + 1);
        let bt = pg::type_base(relation_attr.ty as u32)?;
        a.action = (s & 0xFFFF) | ((bt & 0xFFFF_FFFF) << 32);
        return Ok(true);
    }
    Ok(false)
}
