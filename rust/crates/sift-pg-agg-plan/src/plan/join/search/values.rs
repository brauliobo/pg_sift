use crate::pg::{node_ptr, opt_abi, planner_node};
use crate::plan::abi::join::CSiftAggJoinDim as Dim;
use crate::plan::host::{join, pg};
use crate::plan::join::pg::{ExprMutate, p_u64, pg_var_info};
use sift_col_api::agg_join::host::{JM_INNER_EQUI, JM_LEFT_EQUI, JM_RANGE_LEFT, JM_RANGE_SMALL};
use sift_host::SiftError;
use sift_pg_base::pg::{
    borrow::{PgListRef, PgRef},
    exprs, planner,
};
use sift_pg_sys::pg as sys;
use std::cmp::Ordering;

type List<'a> = PgListRef<'a, sys::Node>;
type Root<'a> = PgRef<'a, sys::PlannerInfo>;
type Constant<'a> = PgRef<'a, sys::Const>;
type Found = Result<bool, SiftError>;

fn cell(row: List<'_>, att: i16) -> Option<Constant<'_>> {
    exprs::unrelabeled(row.get(usize::try_from(att).ok()?.checked_sub(1)?)?)?.cast()
}
struct ValuesSubstitution<'a> {
    rti: u32,
    row: List<'a>,
    ok: bool,
}
impl ExprMutate for ValuesSubstitution<'_> {
    fn step(&mut self, n: u64) -> Result<u64, SiftError> {
        if n == 0 || !self.ok {
            return Ok(0);
        }
        if (crate::plan::host::join::jpg_node_tag(planner_node(&node_ptr(n).cast()))? as u32) != 1 {
            return join::mutate_expr(n, self);
        }
        let (id, att, _, level, ..) = pg_var_info(planner_node(&p_u64(n)))?;
        if level == 0
            && id == self.rti
            && let Some(value) = cell(self.row, att)
        {
            return crate::plan::bridge::pg::copy_object(opt_abi(Some(value)));
        }
        self.ok = false;
        Ok(0)
    }
}
fn range_cell<'a>(
    root: Root<'a>,
    rti: u32,
    row: List<'a>,
    att: i16,
    key: Option<PgRef<'a, sys::Node>>,
) -> Result<Option<Constant<'a>>, SiftError> {
    let Some(key) = key else { return Ok(cell(row, att)) };
    let mut vars = ValuesSubstitution { rti, row, ok: true };
    let sub = vars.step(crate::plan::bridge::pg::copy_object(opt_abi(Some(key)))?)?;
    if !vars.ok {
        return Ok(None);
    }
    let value = pg::ast_eval_const(p_u64(sub), root.as_ptr().cast())?;
    // SAFETY: constant folding returns a node in the planner context.
    Ok(unsafe { PgRef::from_raw(value.cast()) }.and_then(exprs::unrelabeled).and_then(|n| n.cast()))
}
fn disjoint(root: Root<'_>, rti: u32, rows: List<'_>, dim: &Dim, key: PgRef<'_, sys::Var>) -> Found {
    let info = pg::type_cache(key.vartype().into(), 0x800 | 0x200 | 2)?;
    if info.element.is_null() || info.cache.is_null() {
        return Ok(false);
    }
    // SAFETY: the type cache and key expression are live during this planner call.
    let (cache, expr) =
        unsafe { (PgRef::from_raw(info.cache.cast()), PgRef::<sys::Node>::from_raw(dim.kexpr[0].cast_mut().cast())) };
    if let Some(e) = expr
        && (planner::is_volatile(Some(e))?
            || !crate::plan::expr::compile::pgexpr_plan_ok(None, unsafe {
                sift_pg_base::pg::borrow::PgRef::from_raw(e.as_ptr().cast())
            })?)
    {
        return Ok(false);
    }
    let mut ranges = Vec::with_capacity(rows.len());
    for row in rows.iter() {
        let Some(row) = row.and_then(|n| n.list()) else { return Ok(false) };
        let Some(c) = range_cell(root, rti, row, key.varattno(), expr)? else { return Ok(false) };
        let Some(value) = c.value() else { continue };
        if pg::range_empty(value as u64)? == 0 {
            // SAFETY: detoasting a non-null range yields a value live through the sort.
            ranges.push(unsafe { PgRef::from_raw(pg::range_value(value as u64)?.cast()) });
        }
    }
    let mut error = None;
    sift_host::sort::sort_by(&mut ranges, &mut |&a, &b| {
        if error.is_some() {
            return Ordering::Equal;
        }
        match pg::range_compare(cache, a, b) {
            Ok(order) => order.cmp(&0),
            Err(e) => {
                error = Some(e);
                Ordering::Equal
            }
        }
    });
    if let Some(e) = error {
        return Err(e);
    }
    for pair in ranges.windows(2) {
        if pg::range_overlap(cache, pair[0], pair[1])? != 0 {
            return Ok(false);
        }
    }
    Ok(true)
}
pub(super) fn unique(root: Root<'_>, dim: &Dim, rti: u32) -> Found {
    if dim.lateral || dim.nkeys != 1 {
        return Ok(false);
    }
    let Some(entry) = root.rte(rti) else { return Ok(false) };
    if entry.rtekind() != sys::RTEKind::RTE_VALUES {
        return Ok(false);
    }
    let rows = entry.values_lists();
    let range = matches!(dim.mode, JM_RANGE_SMALL | JM_RANGE_LEFT);
    if rows.len() > if range { 256 } else { 64 } {
        return Ok(false);
    }
    // SAFETY: this single-key dimension owns a live key variable.
    let key = unsafe { planner::live::<sys::Var, _>(dim.key[0].cast_mut())? };
    if range {
        return Ok(rows.len() <= 1 || disjoint(root, rti, rows, dim, key)?);
    }
    if !matches!(dim.mode, JM_INNER_EQUI | JM_LEFT_EQUI)
        || !dim.kexpr[0].is_null()
        || dim.null_safe[0]
        || dim.kopno[0] == 0
    {
        return Ok(false);
    }
    let coll = dim.kcoll[0].into();
    let eq = pg::operator_info(dim.kopno[0].into())?.function;
    if eq == 0 || join::ext::coll_det(coll)? == 0 {
        return Ok(false);
    }
    if rows.len() <= 1 {
        return Ok(true);
    }
    let mut values = Vec::with_capacity(rows.len());
    for row in rows.iter() {
        let Some(c) = row.and_then(|n| n.list()).and_then(|r| cell(r, key.varattno())) else { return Ok(false) };
        let Some(value) = c.value() else { continue };
        for &prior in &values {
            if pg::call_binary_bool(eq, coll, prior, value as u64)? != 0 {
                return Ok(false);
            }
        }
        values.push(value as u64);
    }
    Ok(true)
}
