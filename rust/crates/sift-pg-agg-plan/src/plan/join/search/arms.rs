use super::ext::ro::spec_gen_raises;
use crate::ile::safety;
use crate::plan::{
    abi::{join::CSiftAggJoinShape, rewrite::CAggPlan},
    host::join,
    join::pg::{ExprMutate, SVD_ARITH, SVD_NUM_EXPR, p_u64, pg_expr_type_mod_coll, u64_p},
    tail::lateral_arms::sift_agg_is_lateral_arm_case,
};
use sift_host::SiftError;
use sift_pg_base::pg::{
    borrow::{PgListRef, PgRef},
    exprs, tree,
};
use sift_pg_sys::pg as sys;
type Root<'a> = PgRef<'a, sys::PlannerInfo>;
type Case<'a> = PgRef<'a, sys::CaseExpr>;
type Node<'a> = PgRef<'a, sys::Node>;
type Found = Result<bool, SiftError>;

fn always_reads(node: Option<Node<'_>>, needle: Option<Node<'_>>) -> Found {
    let Some(n) = node else { return Ok(false) };
    if exprs::equal(Some(n), needle)? {
        return Ok(true);
    }
    if let Some(b) = n.cast::<sys::BoolExpr>() {
        return always_reads(b.args().get(0), needle);
    }
    if matches!(
        n.tag(),
        sys::NodeTag::T_DistinctExpr
            | sys::NodeTag::T_OpExpr
            | sys::NodeTag::T_FuncExpr
            | sys::NodeTag::T_RelabelType
            | sys::NodeTag::T_CoerceViaIO
            | sys::NodeTag::T_BooleanTest
    ) {
        return tree::any_child(n, |child| always_reads(Some(child), needle));
    }
    Ok(false)
}
struct CoveredArms<'a> {
    root: Root<'a>,
    filter: Case<'a>,
}
impl CoveredArms<'_> {
    fn covers(&self, case: Case<'_>) -> Found {
        let root = self.root;
        if !sift_agg_is_lateral_arm_case(crate::pg::opt_abi(Some(root)), crate::pg::opt_abi(Some(case)))?
            || case.args().is_empty()
            || case.args().len() != self.filter.args().len()
        {
            return Ok(false);
        }
        for (index, (candidate, filter)) in
            case.args().of::<sys::CaseWhen>().zip(self.filter.args().of::<sys::CaseWhen>()).enumerate()
        {
            if index == 0 {
                if !exprs::equal(candidate.expr(), filter.expr())?
                    || safety::planned_expression_raises(root, candidate.result())?
                {
                    return Ok(false);
                }
            } else if safety::planned_expression_raises(root, candidate.result())?
                && !always_reads(filter.result(), candidate.result())?
            {
                return Ok(false);
            }
        }
        Ok(!safety::planned_expression_raises(root, case.defresult())?
            || always_reads(self.filter.defresult(), case.defresult())?)
    }
}
impl ExprMutate for CoveredArms<'_> {
    fn step(&mut self, n: u64) -> Result<u64, SiftError> {
        // SAFETY: the mutator receives a live node from the target list or NIL.
        let Some(node) = (unsafe { PgRef::<sys::Node>::from_raw(p_u64(n)) }) else { return Ok(0) };
        if let Some(case) = node.cast::<sys::CaseExpr>()
            && self.covers(case)?
        {
            let (ty, typmod, coll) = pg_expr_type_mod_coll(crate::pg::planner_node(&node.as_ptr().cast()))?;
            return join::complex::set_param_paramkind_fields(ty.into(), typmod as u32 as u64, coll.into())
                .map(|out| u64_p(out[0]));
        }
        join::mutate_expr(n, self)
    }
}
pub(super) fn post_join_safe(plan: &CAggPlan, sh: &CSiftAggJoinShape) -> Found {
    if sh.nd != 1 || sh.dim[0].nkeys != 0 || !sh.dim[0].on.is_null() {
        return Ok(false);
    }
    // SAFETY: residual restrictions belong to this join shape.
    let residual = unsafe { PgListRef::<sys::Node>::from_raw(sh.resid.cast()) };
    if residual.len() != 1 {
        return Ok(false);
    }
    let Some(filter) =
        residual.of::<sys::RestrictInfo>().next().and_then(|ri| ri.clause()).and_then(PgRef::cast::<sys::CaseExpr>)
    else {
        return Ok(false);
    };
    let root = plan.inputs().planner.ok_or_else(|| SiftError::invariant("missing join planner"))?;
    if !sift_agg_is_lateral_arm_case(crate::pg::opt_abi(Some(root)), crate::pg::opt_abi(Some(filter)))? {
        return Ok(false);
    }
    let Some(query) = root.parse() else { return Ok(false) };
    let sp = &plan.spec;
    let first = filter.args().of::<sys::CaseWhen>().next().and_then(|arm| arm.result());
    if safety::planned_expression_raises(root, first)?
        || spec_gen_raises(sp)?
        || plan.derive_raises
        || safety::planned_expression_raises(
            crate::pg::required_node(&plan.root.cast())?,
            crate::pg::planner_node(&sp.filter.cast()),
        )?
        || safety::planned_expression_raises(root, query.having_qual())?
        || sp.derive.iter().take(sp.nderive as usize).any(|d| matches!(d.kind, SVD_ARITH | SVD_NUM_EXPR))
    {
        return Ok(false);
    }
    let stripped = CoveredArms { root, filter }.step(u64_p(query.target_list().as_ptr()))?;
    Ok(!safety::planned_expression_raises(
        crate::pg::required_node(&plan.root.cast())?,
        crate::pg::planner_node(&p_u64(stripped)),
    )?)
}
