//! Relations of the query that list constant rows.

use crate::plan::pb::cost::cte_root_rs;
use crate::plan::scope::keys_cube::{ST_SETOP, query_plain_select_shape};
use crate::plan::scope::matching::pairs::cte_query;
use crate::plan::scope::pg as scope_pg;
use crate::plan::scope::pg::nodes;
use crate::plan::scope::pg_leaf::{list_len, list_nth, list_ptrs, p2u, rel_at, rte_fetch, strip_relabel, tag, u2p};
use sift_abi::{HostPlannerInfo, PgNode};
use sift_host::SiftError;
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
pub struct PlannedRel {
    pub root: *mut HostPlannerInfo,
    pub rel: *mut PgNode,
}

impl PlannedRel {
    pub(super) fn range_entry(self) -> Result<*mut PgNode, SiftError> {
        rte_fetch(self.root.cast(), scope_pg::relation_base(self.rel)?.0 as u32)
    }

    /// No condition of the query filters it or joins it by equality, and it reads no other relation.
    pub fn is_unfiltered(self) -> Result<bool, SiftError> {
        let (_, conditions, lateral, equalities) = scope_pg::relation_base(self.rel)?;
        Ok(conditions == 0 && lateral == 0 && equalities & 1 == 0)
    }

    /// The rows of a relation without filters that lists constant rows.
    pub fn const_rows(self) -> Result<Option<ConstRows>, SiftError> {
        if scope_pg::relation_base(self.rel)?.1 != 0 {
            return Ok(None);
        }
        let rows = self.values_rows()?;
        if rows.is_some() { Ok(rows) } else { self.union_rows() }
    }

    /// The rows of a `VALUES` list, or of a CTE that only selects from one.
    pub fn values_rows(self) -> Result<Option<ConstRows>, SiftError> {
        let rte = self.range_entry()?;
        let (flags, lists, _) = scope_pg::range_entry(rte)?;
        match flags & 0xF {
            VALUES if flags & (LATERAL | SECURITY_QUALS) == 0 => const_lists(lists),
            CTE if flags & BARRIERS == 0 => {
                let body = cte_root_rs(self.root, rte);
                if body.is_null() { Ok(None) } else { selected_rows(scope_pg::planner_query(body.cast())?.0) }
            }
            _ => Ok(None),
        }
    }

    /// The rows of a `UNION ALL` of `SELECT <constants>`, from a subquery or a CTE.
    fn union_rows(self) -> Result<Option<ConstRows>, SiftError> {
        let rte = self.range_entry()?;
        let (flags, subquery, _) = scope_pg::range_entry(rte)?;
        if flags & BARRIERS != 0 {
            return Ok(None);
        }
        let query = match flags & 0xF {
            SUBQUERY => match scope_pg::relation_size(self.rel)?[3] {
                0 => u2p(subquery),
                subroot => scope_pg::planner_query(u2p(subroot))?.0,
            },
            CTE => cte_query(self.root, rte)?,
            _ => return Ok(None),
        };
        if query.is_null() {
            return Ok(None);
        }
        let range_table = scope_pg::query_shape(query)?[1];
        let mut rows = ConstRows::new();
        let complete = walk_union_all_rtrefs(p2u(scope_pg::query_clauses(query)?.0), &mut |rti| {
            let Some(row) = selected_constants(u2p(list_nth(range_table, rti - 1)?))? else {
                return Ok(false);
            };
            let fits = rows.len() < MAX_ROWS && rows.first().is_none_or(|first| first.len() == row.len());
            rows.push(row);
            Ok(fits)
        })?;
        Ok((complete && rows.len() > 1).then_some(rows))
    }
}

/// The one relation of `rels` that lists rows and is joined by nothing but conditions on the summarized table.
pub fn find_period_rel(
    root: *mut HostPlannerInfo,
    rels: impl IntoIterator<Item = i32>,
) -> Result<Option<(*mut PgNode, ConstRows)>, SiftError> {
    let mut found = None;
    for rti in rels {
        let rel = rel_at(root.cast(), rti)?;
        let listed = PlannedRel { root, rel };
        if !rel.is_null()
            && listed.is_unfiltered()?
            && let Some(rows) = listed.const_rows()?
            && found.replace((rel, rows)).is_some()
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
fn selected_constants(rte: *mut PgNode) -> Result<Option<Vec<u64>>, SiftError> {
    let (flags, arm, _) = scope_pg::range_entry(rte)?;
    if flags & 0xF != SUBQUERY || flags & (LATERAL | SECURITY_QUALS | SECURITY_BARRIER) != 0 {
        return Ok(None);
    }
    if !query_plain_select_shape(u2p(arm), true)? {
        return Ok(None);
    }
    let [_, _, join_tree, targets] = scope_pg::query_shape(u2p(arm))?;
    if join_tree != 0 {
        let (from, quals) = nodes::fromexpr_fromlist_fields(join_tree)?;
        if from != 0 || !quals.is_null() {
            return Ok(None);
        }
    }
    let mut row = Vec::new();
    for target in list_ptrs(targets) {
        let (expr, resjunk) = nodes::target_entry_fields(target)?;
        if resjunk == 0 {
            let Some(value) = constant(expr)? else {
                return Ok(None);
            };
            row.push(value);
        }
    }
    Ok((!row.is_empty()).then_some(row))
}

/// Calls `on_rti` for the arms of a `UNION ALL`, in order. False when `on_rti` stops or a set operation is another one.
pub fn walk_union_all_rtrefs(
    node: u64,
    on_rti: &mut impl FnMut(i32) -> Result<bool, SiftError>,
) -> Result<bool, SiftError> {
    if node == 0 {
        return Ok(false);
    }
    match tag(node)? {
        ST_SETOP => {
            let [flags, left, right, _] = nodes::setoperationstmt_op_fields(u2p(node))?;
            Ok(flags & 3 == 3 && walk_union_all_rtrefs(left, on_rti)? && walk_union_all_rtrefs(right, on_rti)?)
        }
        ST_RTREF => on_rti(nodes::rangetblref_rtindex(node)? as i32),
        _ => Ok(false),
    }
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
