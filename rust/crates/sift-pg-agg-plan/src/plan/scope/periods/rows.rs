//! Relations of the query that list constant rows.

use crate::pg::PlanRootOpt;
use crate::plan::pb::cost::cte_root_rs;
use crate::plan::pb::sys_ref;
use crate::plan::scope::keys_cube::query_plain_select_shape;
use crate::plan::scope::matching::pairs::cte_query;
use crate::plan::scope::matching::range_entry_at;
use crate::plan::scope::pg as scope_pg;
use crate::plan::scope::pg::nodes;
use crate::plan::scope::pg_leaf::{list_len, list_nth, list_ptrs, p2u, strip_relabel, tag, u2p};
use sift_abi::PgNode;
use sift_host::SiftError;
use sift_pg_base::pg::borrow::PgRef;
use sift_pg_sys::pg as sys;
use sift_vec::scope_plan::{ST_CONST, ST_RTREF, ST_VAR};

/// Rows of `Const` nodes.
pub type ConstRows = Vec<Vec<u64>>;

const MAX_ROWS: usize = 16;
const VALUES: u64 = 1;
pub(super) const SUBQUERY: u64 = 2;
pub(super) const CTE: u64 = 3;
const LATERAL: u64 = 1 << 4;
const SECURITY_QUALS: u64 = 1 << 5;
const SELF_REFERENCE: u64 = 1 << 6;
const SECURITY_BARRIER: u64 = 1 << 8;
pub(super) const BARRIERS: u64 = LATERAL | SECURITY_QUALS | SELF_REFERENCE | SECURITY_BARRIER;

/// A relation of a query being planned.
#[derive(Copy, Clone, Debug)]
pub struct PlannedRel<'p> {
    pub root: PgRef<'p, sys::PlannerInfo>,
    pub rel: PgRef<'p, sys::RelOptInfo>,
}

impl<'p> PlannedRel<'p> {
    pub(super) fn range_entry(self) -> Option<PgRef<'p, sys::RangeTblEntry>> {
        self.root.rte(self.rel.relid())
    }

    /// No condition of the query filters it or joins it by equality, and it reads no other relation.
    pub fn is_unfiltered(self) -> Result<bool, SiftError> {
        let (_, conditions, lateral, equalities) = scope_pg::relation_base(self.rel.as_ptr().cast())?;
        Ok(conditions == 0 && lateral == 0 && equalities & 1 == 0)
    }

    /// The rows of a relation without filters that lists constant rows.
    pub fn const_rows(self) -> Result<Option<ConstRows>, SiftError> {
        if scope_pg::relation_base(self.rel.as_ptr().cast())?.1 != 0 {
            return Ok(None);
        }
        let rows = self.values_rows()?;
        if rows.is_some() { Ok(rows) } else { self.union_rows() }
    }

    /// The rows of a `VALUES` list, or of a CTE that only selects from one.
    pub fn values_rows(self) -> Result<Option<ConstRows>, SiftError> {
        let Some(rte) = self.range_entry() else { return Ok(None) };
        let (flags, lists, _) = scope_pg::range_entry(rte.as_ptr().cast())?;
        match flags & 0xF {
            VALUES if flags & (LATERAL | SECURITY_QUALS) == 0 => const_lists(lists),
            CTE if flags & BARRIERS == 0 => {
                let body = cte_root_rs(crate::plan::pb::host_ref(Some(self.root)), Some(rte));
                let Some(body) = body else { return Ok(None) };
                selected_rows(scope_pg::planner_query(body.as_ptr().cast())?.0)
            }
            _ => Ok(None),
        }
    }

    /// The rows of a `UNION ALL` of `SELECT <constants>`, from a subquery or a CTE.
    fn union_rows(self) -> Result<Option<ConstRows>, SiftError> {
        let Some(rte) = self.range_entry() else { return Ok(None) };
        let (flags, subquery, _) = scope_pg::range_entry(rte.as_ptr().cast())?;
        if flags & BARRIERS != 0 {
            return Ok(None);
        }
        let query = match flags & 0xF {
            SUBQUERY => match self.rel.subroot() {
                None => u2p(subquery),
                Some(subroot) => scope_pg::planner_query(subroot.as_ptr().cast())?.0,
            },
            CTE => cte_query(self.root.as_ptr().cast(), rte.as_ptr().cast())?,
            _ => return Ok(None),
        };
        let Some(query) = (unsafe { PgRef::<sys::Query>::from_raw(query.cast()) }) else { return Ok(None) };
        let mut rows = ConstRows::new();
        let complete = walk_union_all_rtrefs(query.set_operations(), &mut |rti| {
            let Some(entry) = range_entry_at(query, rti) else { return Ok(false) };
            let Some(row) = selected_constants(entry)? else { return Ok(false) };
            let fits = rows.len() < MAX_ROWS && rows.first().is_none_or(|first| first.len() == row.len());
            rows.push(row);
            Ok(fits)
        })?;
        Ok((complete && rows.len() > 1).then_some(rows))
    }
}

/// The one relation of `rels` that lists rows and is joined by nothing but conditions on the summarized table.
pub fn find_period_rel(
    root: PlanRootOpt<'_>,
    rels: impl IntoIterator<Item = i32>,
) -> Result<Option<(*mut PgNode, ConstRows)>, SiftError> {
    let Some(root) = sys_ref(root) else { return Ok(None) };
    let mut found = None;
    for rti in rels {
        let Some(rel) = root.rel(rti as u32) else { continue };
        let listed = PlannedRel { root, rel };
        if listed.is_unfiltered()?
            && let Some(rows) = listed.const_rows()?
            && found.replace((rel.as_ptr().cast(), rows)).is_some()
        {
            return Ok(None);
        }
    }
    Ok(found)
}

fn const_lists(lists: u64) -> Result<Option<ConstRows>, SiftError> {
    let mut rows = ConstRows::new();
    for list in list_ptrs(lists) {
        let mut row = Vec::new();
        for value in list_ptrs(list) {
            let Some(folded) = constant(value)? else {
                return Ok(None);
            };
            row.push(folded);
        }
        rows.push(row);
    }
    Ok((!rows.is_empty()).then_some(rows))
}

/// The rows of `SELECT <columns and constants> FROM (VALUES ...)`.
fn selected_rows(query: *mut PgNode) -> Result<Option<ConstRows>, SiftError> {
    if query.is_null() {
        return Ok(None);
    }
    let [shape, range_table, join_tree, targets] = scope_pg::query_shape(query)?;
    if shape & 3 != 3 {
        return Ok(None);
    }
    let from = nodes::fromexpr_fromlist_fields(join_tree)?.0;
    if list_len(from)? != 1 || tag(list_nth(from, 0)?)? != ST_RTREF {
        return Ok(None);
    }
    let rti = nodes::rangetblref_rtindex(list_nth(from, 0)?)?;
    let (flags, lists, _) = scope_pg::range_entry(u2p(list_nth(range_table, rti as i32 - 1)?))?;
    if flags & 0xF != VALUES || flags & (LATERAL | SECURITY_QUALS) != 0 {
        return Ok(None);
    }
    let Some(rows) = const_lists(lists)? else {
        return Ok(None);
    };
    let mut columns = Vec::new();
    for target in list_ptrs(targets) {
        let (expr, resjunk) = nodes::target_entry_fields(target)?;
        if resjunk != 0 {
            return Ok(None);
        }
        let (kind, value) = strip_relabel(expr)?;
        let column = if kind == ST_VAR { Some(scope_pg::variable(value, 0)?) } else { None };
        columns.push(match column {
            Some([rel, att, 0, _]) if rel == rti && att as i16 > 0 => Ok(att as usize - 1),
            None => match constant(expr)? {
                Some(folded) => Err(folded),
                None => return Ok(None),
            },
            _ => return Ok(None),
        });
    }
    let select = |row: &Vec<u64>| -> Option<Vec<u64>> {
        columns.iter().map(|column| column.map_or_else(Some, |at| row.get(at).copied())).collect()
    };
    Ok(rows.iter().map(select).collect::<Option<ConstRows>>().filter(|_| !columns.is_empty()))
}

/// The values of `SELECT <constants>` in the range table of a `UNION ALL`.
fn selected_constants(rte: PgRef<'_, sys::RangeTblEntry>) -> Result<Option<Vec<u64>>, SiftError> {
    if rte.rtekind() != sys::RTEKind::RTE_SUBQUERY
        || rte.lateral()
        || !rte.security_quals().is_empty()
        || rte.security_barrier()
    {
        return Ok(None);
    }
    let Some(arm) = rte.subquery() else { return Ok(None) };
    if !query_plain_select_shape(arm.as_ptr().cast(), true)?
        || arm.jointree().is_some_and(|tree| !tree.fromlist().is_empty() || tree.quals().is_some())
    {
        return Ok(None);
    }
    let mut row = Vec::new();
    for target in arm.target_list().of::<sys::TargetEntry>().filter(|t| !t.resjunk()) {
        let Some(expr) = target.expr() else { return Ok(None) };
        let Some(value) = constant(p2u(expr.as_ptr()))? else { return Ok(None) };
        row.push(value);
    }
    Ok((!row.is_empty()).then_some(row))
}

/// Calls `on_rti` for the arms of a `UNION ALL`, in order. False when `on_rti` stops or a set operation is another one.
pub fn walk_union_all_rtrefs(
    node: Option<PgRef<'_, sys::Node>>,
    on_rti: &mut impl FnMut(i32) -> Result<bool, SiftError>,
) -> Result<bool, SiftError> {
    let Some(node) = node else { return Ok(false) };
    if let Some(reference) = node.cast::<sys::RangeTblRef>() {
        return on_rti(reference.rtindex());
    }
    let Some(op) = node.cast::<sys::SetOperationStmt>() else { return Ok(false) };
    Ok(op.op() == sys::SetOperation::SETOP_UNION
        && op.all()
        && walk_union_all_rtrefs(op.larg(), on_rti)?
        && walk_union_all_rtrefs(op.rarg(), on_rti)?)
}

/// The constant that `expr` folds to.
pub fn constant(expr: u64) -> Result<Option<u64>, SiftError> {
    let (kind, value) = strip_relabel(expr)?;
    if kind == ST_CONST {
        return Ok(Some(value));
    }
    let (kind, value) = strip_relabel(p2u(nodes::eval_const(u2p(expr))?))?;
    Ok((kind == ST_CONST).then_some(value))
}
