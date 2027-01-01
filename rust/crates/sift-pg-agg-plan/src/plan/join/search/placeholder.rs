use crate::ile::safety;
use crate::plan::host::pg;
use sift_host::SiftError;
use sift_pg_base::pg::{
    borrow::{PgRef, PgSet},
    exprs,
    nodes::OperatorKind,
    planner, tree,
};
use sift_pg_sys::pg as sys;
type Root<'a> = PgRef<'a, sys::PlannerInfo>;
type Node<'a> = PgRef<'a, sys::Node>;
type Found = Result<bool, SiftError>;

fn null_on_null(node: Node<'_>) -> Found {
    if let Some((OperatorKind::NullIf, op)) = node.operator() {
        let (Some(left), Some(right)) = (op.args().get(0), op.args().get(1)) else { return Ok(false) };
        return Ok(null_on_null(left)? && !safety::node_nonstrict_impl(right.as_ptr().cast())?);
    }
    safety::node_null_on_null_impl(crate::pg::planner_node(&node.as_ptr().cast()))
}
pub fn column_free_safe(node: Node<'_>) -> bool {
    let Some(n) = exprs::unrelabeled(node) else { return true };
    n.cast::<sys::Const>().is_some()
        || n.cast::<sys::Param>().is_some_and(|p| p.paramkind() == sys::ParamKind::PARAM_EXTERN)
        || n.list().is_some_and(|args| args.iter().flatten().all(column_free_safe))
}
fn raises_without_columns(n: Node<'_>) -> Found {
    if pg::ast_has_vars(n.as_ptr().cast())? == 0 {
        return Ok(!column_free_safe(n));
    }
    tree::any_child(n, raises_without_columns)
}
pub(crate) fn placeholder_is_expr(root: Option<Root<'_>>, ph: PgRef<'_, sys::PlaceHolderVar>) -> Found {
    let Some(root) = root else { return Ok(false) };
    let Some(expr) = ph.phexpr() else { return Ok(false) };
    if ph.phlevelsup() != 0 {
        return Ok(false);
    }
    let vars = planner::varnos(Some(root), expr)?;
    if vars.is_empty() {
        return Ok(false);
    }
    let at = pg::placeholder_eval(root.as_ptr().cast(), ph.as_ptr().cast())?;
    // SAFETY: the planner owns the evaluation set for this placeholder.
    Ok(vars.is_subset(unsafe { PgSet::from_raw(at.cast()) })
        && null_on_null(expr)?
        && !raises_without_columns(expr)?
        && !planner::is_volatile(Some(expr))?
        && !planner::has_subplans(Some(expr))?)
}
fn opaque(root: Root<'_>, expr: Option<Node<'_>>) -> Found {
    tree::finds(expr, false, &mut |n| {
        if let Some(ph) = n.cast::<sys::PlaceHolderVar>()
            && !placeholder_is_expr(Some(root), ph)?
        {
            return Ok(Some(true));
        }
        Ok(None)
    })
}
pub(crate) fn join_placeholder_in_quals(root: Root<'_>, base: PgSet<'_>) -> Found {
    if root.placeholder_list().is_empty() {
        return Ok(false);
    }
    for rel in base.iter().filter_map(|id| root.rel(id)) {
        for list in [rel.baserestrictinfo(), rel.joininfo()] {
            for ri in list.of::<sys::RestrictInfo>() {
                if opaque(root, ri.clause())? {
                    return Ok(true);
                }
            }
        }
    }
    for ec in root.eq_classes().of::<sys::EquivalenceClass>().filter(|ec| !ec.ec_sources().is_empty()) {
        for em in ec.ec_members().of::<sys::EquivalenceMember>() {
            if opaque(root, em.em_expr())? {
                return Ok(true);
            }
        }
    }
    Ok(false)
}
