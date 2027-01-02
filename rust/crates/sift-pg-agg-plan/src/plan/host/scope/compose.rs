#![cfg(feature = "host-pg")]
use crate::pg::{planner_node, required_node};
use crate::plan::expr::compile::strip_zero_interval;
use crate::plan::expr::lower::sift_agg_vexpr_quals;
use crate::plan::host::client::arr_rw;
use crate::plan::host::invoke::caught;
use crate::plan::host::invoke::raw;
use crate::plan::host::{inspect, pg, snapshot};
use crate::plan::scope::col_keys::sift_keymap_type;
use core::ptr;
use sift_abi::PgNode;
use sift_host::SiftError;
use sift_pg_agg_abi::externs::{FunctionCall1Coll, FunctionCall2Coll};
pub fn scope_catalog(a: &mut crate::plan::host::operations::ApScopeCatalog) -> Result<bool, SiftError> {
    let sub = a.action;
    let v0 = a.lookup;
    let v1 = a.flags;
    let [p0, p1] = [a.object, a.descriptor.cast()];
    let in_u = |i: usize| -> *mut PgNode {
        if a.context.is_null() {
            ptr::null_mut()
        } else {
            raw!(crate::guard::opt_slice(a.context.cast::<*mut PgNode>(), i + 1)[i])
        }
    };
    if sub == 3 && (a.kind == 7 || a.kind == 8) {
        a.action = if a.kind == 7 {
            (caught!(
                FunctionCall1Coll,
                (in_u(0)).cast(),
                ((in_u(1)) as usize as u64) as u32,
                (in_u(2)) as usize as u64
            )?) as u64
        } else {
            (caught!(
                FunctionCall2Coll,
                (in_u(0)).cast(),
                ((in_u(1)) as usize as u64) as u32,
                (in_u(2)) as usize as u64,
                (in_u(3)) as usize as u64,
            )?) as u64
        };
        return Ok(true);
    }
    if sub == 6 && a.kind == 6 && matches!(v1, 32 | 33 | 37 | 40 | 41 | 45 | 50) {
        a.action = match v1 {
            32 => u64::from(sift_keymap_type(v0 as u32)),
            33 => u64::from(crate::plan::scope::dim_compose::dimension_groups::expr_hashable_det(crate::pg::opt_abi(
                planner_node::<sift_pg_sys::Node>(&p0.cast()),
            ))?),
            37 => u64::from(crate::ile::safety::rel_security_ok_impl(
                required_node(&p0.cast())?,
                planner_node(&p1.cast()),
            )?),
            40 => u64::from(crate::ile::safety::planned_dim_may_raise_impl(
                required_node(&p0.cast())?,
                planner_node(&p1.cast()),
            )?),
            41 => u64::from(crate::ile::safety::planned_query_may_raise_impl(required_node(&p0.cast())?)?),
            45 => u64::from(crate::ile::safety::rinfos_may_raise_impl(crate::pg::planner_list(&p0.cast()))?),
            _ => strip_zero_interval(crate::plan::host::invoke::opt_ref!(p0))?.as_ptr() as usize as u64,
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
        let split = crate::plan::host::invoke::need_mut!(
            a.relation.cast::<sift_pg_agg_exec::abi::win_topn::CSiftAggSplitQuals>(),
            "missing CSiftAggSplitQuals"
        )?;
        let ok = a.input.is_null()
            || u64::from(caught!(
                sift_agg_vexpr_quals,
                cx.cast(),
                a.input.cast(),
                (a.value) as u32,
                a.target.cast(),
                a.expression.cast(),
                split.machine.as_mut_ptr().cast(),
            )?) != 0;
        split.has_machine = !a.input.is_null();
        a.action = u64::from(ok);
        return Ok(true);
    }
    if a.action == 4 && a.kind >= 0 && !a.plan.is_null() {
        let opf = arr_rw(
            raw!((*a.plan.cast::<sift_pg_sys::pg::RelationData>()).rd_opfamily.cast()),
            4,
            a.kind as u64,
            false,
            0,
        );
        let s = pg::operator_strategy(a.value, opf)?;
        let relation_attr = inspect::relation_attr(crate::plan::host::invoke::planner_live!(a.plan)?, a.kind + 1);
        let bt = pg::type_base(relation_attr.ty as u32)?;
        a.action = (s & 0xFFFF) | ((bt & 0xFFFF_FFFF) << 32);
        return Ok(true);
    }
    Ok(false)
}
use sift_pg_base::pg::borrow::PgRefOpt;
