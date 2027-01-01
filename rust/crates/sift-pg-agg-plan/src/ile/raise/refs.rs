//! What an expression reads: parameters, columns, outer queries and expressions of an index.

use super::{Found, Item, PlanMemo, Query, address};
use crate::ile::key_rels::{Expr, Root};
use crate::ile::native;
use crate::ile::pg::{MutAction, own_column, tree_mutate};
use core::cell::RefCell;
use sift_pg_base::pg::borrow::PgRef;
use sift_pg_base::pg::borrow::PgRefOpt as _;
use sift_pg_base::pg::tree::{OuterRefs, any_child, finds};
use sift_pg_base::pg::{exprs, planner};
use sift_pg_sys::pg::{self as sys, NodeTag, ParamKind, RTEKind};

const FIRST_SPECIAL_VARNO: i32 = 1;

/// Whether the expression has a parameter, of one kind or of any; `nested` also looks into its queries.
pub(in crate::ile) fn has_param(expr: Expr<'_>, kind: Option<ParamKind>, nested: bool) -> Found {
    finds(expr, nested, &mut |node| {
        let param = node.cast::<sys::Param>();
        Ok(param.map(|param| kind.is_none_or(|kind| param.paramkind() == kind)))
    })
}
/// Whether a function of the expression, or a node that PostgreSQL takes for strict, may give a value for NULL.
pub(in crate::ile) fn is_nonstrict(expr: Expr<'_>) -> Found {
    let mut hidden =
        |node: Item<'_>| Ok(matches!(node.tag(), NodeTag::T_JsonExpr | NodeTag::T_CoerceToDomain).then_some(true));
    Ok(exprs::calls_nonstrict(expr)? || finds(expr, false, &mut hidden)?)
}
/// Whether the expression is NULL for a row whose columns are all NULL.
pub(in crate::ile) fn is_null_on_null(expr: Expr<'_>) -> Found {
    let mut local = |node: Item<'_>| Ok(node.cast::<sys::Var>().map(|var| var.varlevelsup() == 0));
    Ok(finds(expr, false, &mut local)? && !is_nonstrict(expr)?)
}
/// Whether the expression is the same for every row and runs at any time.
pub(in crate::ile) fn stands_alone(expr: Expr<'_>) -> Found {
    Ok(!planner::is_volatile(expr)?
        && !planner::has_subplans(expr)?
        && !has_param(expr, Some(ParamKind::PARAM_EXEC), false)?)
}

sift_pg_base::pg_backend_local! {
    static OUTER_REFS_MEMO: RefCell<PlanMemo<256>> =
        const { RefCell::new(PlanMemo::new()) };
}
/// Whether an expression in `depth` nested queries reads something outside of them.
pub(in crate::ile) fn has_outer_refs(root: Option<Root<'_>>, depth: u32, node: Item<'_>) -> Found {
    let key = [address(root), address(Some(node)), u64::from(depth), 0, 0, 0];
    PlanMemo::answer(&OUTER_REFS_MEMO, Some(key), || OuterRefs { root, depth }.in_node(node))
}
/// As [`has_outer_refs`] for a query itself.
pub(in crate::ile) fn query_has_outer_refs(root: Option<Root<'_>>, query: Query<'_>) -> Found {
    let key = [address(root), address(Some(query)), 0, 1, query.rtable().as_ptr().addr() as u64, 0];
    PlanMemo::answer(&OUTER_REFS_MEMO, Some(key), || OuterRefs { root, depth: 0 }.in_query(query))
}

/// The one relation whose columns an expression reads.
#[derive(Default)]
struct Reads {
    relation: Option<(i32, u32)>,
    nulled: bool,
}
impl Reads {
    /// Finds a part that is not a function of the columns of one relation.
    fn others(&mut self, node: Item<'_>) -> Found {
        match node.tag() {
            NodeTag::T_Var => {
                let Some(var) = node.cast::<sys::Var>() else { return Ok(true) };
                let relation = (var.varno(), var.varlevelsup());
                let other = self.relation.replace(relation).is_some_and(|known| known != relation);
                self.nulled |= !var.varnullingrels().is_empty();
                Ok(other || var.varattno() <= 0 || var.varno() < FIRST_SPECIAL_VARNO)
            }
            NodeTag::T_Aggref
            | NodeTag::T_WindowFunc
            | NodeTag::T_GroupingFunc
            | NodeTag::T_SubLink
            | NodeTag::T_SubPlan
            | NodeTag::T_PlaceHolderVar
            | NodeTag::T_Param => Ok(true),
            _ => any_child(node, |part| self.others(part)),
        }
    }
}
/// Whether an index of the relation has the value of the call for every row.
pub(super) fn is_indexed(node: Item<'_>, queries: &[Query<'_>], virtual_top: bool) -> Found {
    let mut reads = Reads::default();
    if !matches!(node.tag(), NodeTag::T_FuncExpr | NodeTag::T_OpExpr) || reads.others(node)? {
        return Ok(false);
    }
    let Some((varno, levels)) = reads.relation else { return Ok(false) };
    let Some(level) = queries.len().checked_sub(levels as usize + 1).filter(|&level| !virtual_top || level != 0) else {
        return Ok(false);
    };
    let entry = queries[level].rtable().get(varno as usize - 1).and_then(PgRef::cast::<sys::RangeTblEntry>);
    let Some(entry) = entry.filter(|entry| entry.rtekind() == RTEKind::RTE_RELATION) else { return Ok(false) };
    if reads.nulled && is_nonstrict(Some(node))? {
        return Ok(false);
    }
    let local = tree_mutate(Some(node), false, 0, |part| {
        let Some(mut column) = own_column(part)? else {
            return Ok(MutAction::Recurse);
        };
        column.varnullingrels = core::ptr::null_mut();
        column.varno = 1;
        column.varlevelsup = 0;
        Ok(MutAction::put(column))
    })?;
    native::indexes_bool(u64::from(entry.relid()), u64::from(entry.inh()), local.as_ptr().cast())
}
