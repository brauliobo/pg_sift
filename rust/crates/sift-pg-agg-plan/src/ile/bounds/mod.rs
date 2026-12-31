//! What the conditions of a query tell about the values of an integer, date or timestamp expression.

mod date;
mod int;
mod shift;

use super::native;
use crate::ile_pg_entry;
use core::ffi::c_int;
use sift_abi::PgNode;
use sift_abi::pg::{DATEOID, FIRST_NORMAL_OID, INT2OID, INT4OID, INT8OID, TIMESTAMPOID, TIMESTAMPTZOID};
use sift_agg_exec::bounds::Range;
use sift_host::SiftError;
use sift_pg_base::pg::borrow::{PgListRef, PgRef};
use sift_pg_base::pg::exprs;
use sift_pg_core::sys::crt::host_cb as native_ast;
use sift_pg_sys::Node;
use sift_pg_sys::pg::{self as sys, BoolExprType, CmdType, F_ELEM_CONTAINED_BY_RANGE, RTEKind};

pub(super) use date::cast_dates;
pub(super) use int::{is_constant_in, series_raises};
pub(super) use shift::MAX_DAYS;

type Found = Result<bool, SiftError>;
type Item<'a> = PgRef<'a, Node>;
type Expr<'a> = Option<Item<'a>>;
type List<'a> = PgListRef<'a, Node>;
type Var<'a> = PgRef<'a, sys::Var>;
type Const<'a> = PgRef<'a, sys::Const>;
type Entry<'a> = PgRef<'a, sys::RangeTblEntry>;
type Values = Result<Option<Range>, SiftError>;

const MAX_NESTING: u32 = 4;

/// What holds where an expression runs.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Facts<'a> {
    pub quals: Expr<'a>,
    /// The range table that the columns refer to.
    pub entries: List<'a>,
    /// The query and those around it, the outermost first.
    pub queries: List<'a>,
}
impl Facts<'_> {
    pub const NONE: Self = Self { quals: None, entries: PgListRef::NIL, queries: PgListRef::NIL };
}

/// A column of a VALUES list.
struct Cells<'a> {
    rows: List<'a>,
    at: usize,
}
impl<'a> Cells<'a> {
    fn of(entry: Entry<'a>, attribute: i16) -> Option<Self> {
        let at = usize::try_from(attribute - 1).ok().filter(|_| entry.rtekind() == RTEKind::RTE_VALUES)?;
        Some(Self { rows: entry.values_lists(), at })
    }
    fn iter(&self) -> impl Iterator<Item = Expr<'a>> {
        self.rows.iter().map(|row| row?.list()?.get(self.at))
    }
    /// The least range with the values of all cells; `None` when one of them is unknown.
    fn hull(&self, range_of: impl Fn(Item<'a>) -> Values) -> Values {
        let mut hull = Range::EMPTY;
        for cell in self.iter() {
            let Some(range) = cell.map_or(Ok(None), &range_of)? else { return Ok(None) };
            hull = hull.hull(range);
        }
        Ok(Some(hull))
    }
}

fn constant(expr: Expr<'_>) -> Option<Const<'_>> {
    expr?.cast()
}
/// The value of a constant of one of these types, as PostgreSQL stores it; an empty range for NULL.
fn stored(node: Item<'_>, kinds: &[u32]) -> Option<Range> {
    let constant = node.cast::<sys::Const>().filter(|constant| kinds.contains(&constant.consttype()))?;
    let Some(value) = constant.value() else { return Some(Range::EMPTY) };
    Some(Range::of(match constant.consttype() {
        INT2OID => i64::from(value as i16),
        INT4OID | DATEOID => i64::from(value as i32),
        INT8OID | TIMESTAMPOID | TIMESTAMPTZOID => value as i64,
        _ => return None,
    }))
}
/// The argument of a call of one of these functions with one argument.
fn only_arg<'a>(call: PgRef<'a, sys::FuncExpr>, functions: &[u32]) -> Expr<'a> {
    let args = call.args();
    if args.len() == 1 && functions.contains(&call.funcid()) { args.get(0) } else { None }
}
fn is_same_column(node: Item<'_>, column: Var<'_>) -> bool {
    node.cast::<sys::Var>().is_some_and(|var| {
        (var.varno(), var.varattno(), var.varlevelsup(), var.vartype())
            == (column.varno(), column.varattno(), column.varlevelsup(), column.vartype())
            && var.varnullingrels().iter().eq(column.varnullingrels().iter())
    })
}
fn pair<'a>(call: PgRef<'a, sys::OpExpr>) -> Option<[Item<'a>; 2]> {
    let args = call.args();
    if args.len() == 2 { Some([args.get(0)?, args.get(1)?]) } else { None }
}

/// The btree strategy of `clause` when it compares `column` with another expression.
fn compared<'a>(clause: Item<'a>, column: Var<'_>, kind: u32) -> Result<Option<(c_int, Item<'a>)>, SiftError> {
    let Some(call) = clause.cast::<sys::OpExpr>().filter(|call| call.opno() < FIRST_NORMAL_OID) else {
        return Ok(None);
    };
    let Some([left, right]) = pair(call) else { return Ok(None) };
    let is_right = is_same_column(right, column);
    if !is_right && !is_same_column(left, column) {
        return Ok(None);
    }
    let family = native::type_cache_raw(u64::from(kind))?[0] as u32;
    let strategy = if family == 0 { 0 } else { native_ast::strategy(call.opno(), family)? as c_int };
    if strategy == 0 {
        return Ok(None);
    }
    Ok(Some(if is_right { (6 - strategy, left) } else { (strategy, right) }))
}
/// The range that has the column when `clause` is true.
fn containing_range<'a>(clause: Item<'a>, column: Var<'_>) -> Result<Expr<'a>, SiftError> {
    let Some(call) = clause.cast::<sys::OpExpr>() else { return Ok(None) };
    let Some([_, range]) = pair(call).filter(|&[element, _]| is_same_column(element, column)) else { return Ok(None) };
    Ok((exprs::function_of(call.opno(), call.opfuncid())? == F_ELEM_CONTAINED_BY_RANGE).then_some(range))
}

impl<'a> Facts<'a> {
    fn conjuncts(self) -> Vec<Item<'a>> {
        let mut clauses = Vec::new();
        exprs::conjuncts(self.quals, &mut clauses);
        clauses
    }
    /// `None` when `clause` is no OR or lies too deep, else whether `holds` is true for what each arm tells.
    fn holds_in_arms(
        self,
        clause: Item<'a>,
        depth: u32,
        holds: impl Fn(Self) -> Found,
    ) -> Result<Option<bool>, SiftError> {
        let Some(or) =
            clause.cast::<sys::BoolExpr>().filter(|node| depth < MAX_NESTING && node.boolop() == BoolExprType::OR_EXPR)
        else {
            return Ok(None);
        };
        for arm in or.args().iter() {
            if !holds(Self { quals: arm, ..self })? {
                return Ok(Some(false));
            }
        }
        Ok(Some(!or.args().is_empty()))
    }

    fn entry(self, column: Var<'a>) -> Option<Entry<'a>> {
        let at = usize::try_from(column.varno() - 1).ok().filter(|_| column.varlevelsup() == 0)?;
        self.entries.get(at)?.cast()
    }
    fn cells(self, column: Var<'a>) -> Option<Cells<'a>> {
        Cells::of(self.entry(column)?, column.varattno())
    }
    /// As [`Self::cells`], also for a CTE whose queries only pass the columns of a VALUES list on.
    fn cells_below(self, column: Var<'a>) -> Option<Cells<'a>> {
        let entry = self.entry(column)?;
        let up = entry.ctelevelsup() as usize;
        if entry.rtekind() != RTEKind::RTE_CTE || entry.self_reference() || up >= self.queries.len() {
            return Cells::of(entry, column.varattno());
        }
        let owner = self.queries.get(self.queries.len() - 1 - up)?.cast::<sys::Query>()?;
        let is_read = |cte: &PgRef<'a, sys::CommonTableExpr>| cte.ctename() == entry.ctename() && !cte.cterecursive();
        let mut query =
            owner.cte_list().of::<sys::CommonTableExpr>().find(is_read)?.ctequery()?.cast::<sys::Query>()?;
        let mut attribute = column.varattno();
        loop {
            let entries = query.rtable();
            let is_plain = query.command_type() == CmdType::CMD_SELECT && query.set_operations().is_none();
            let entry = entries.get(0).filter(|_| is_plain && entries.len() == 1)?.cast::<sys::RangeTblEntry>()?;
            let mut targets = query.target_list().of::<sys::TargetEntry>();
            let target = targets.find(|target| target.resno() == attribute)?.expr()?;
            attribute = target.cast::<sys::Var>().filter(|column| column.varlevelsup() == 0)?.varattno();
            if entry.rtekind() != RTEKind::RTE_SUBQUERY {
                return Cells::of(entry, attribute);
            }
            query = entry.subquery()?;
        }
    }
    /// The call whose rows give the column.
    pub(in crate::ile) fn series(self, column: Var<'a>) -> Option<PgRef<'a, sys::FuncExpr>> {
        let entry = self.entry(column).filter(|entry| entry.rtekind() == RTEKind::RTE_FUNCTION)?;
        let functions = entry.functions();
        let function = functions.get(0).filter(|_| functions.len() == 1 && column.varattno() == 1)?;
        let call = function.cast::<sys::RangeTblFunction>()?.funcexpr()?.cast::<sys::FuncExpr>()?;
        call.funcretset().then_some(call)
    }
}

/// # Safety
/// `node` is null or a live node.
pub(super) unsafe extern "C" fn agg_date_in_range(node: *mut PgNode, low: i32, high: i32) -> bool {
    ile_pg_entry!(false, {
        // SAFETY: the caller gives a live node.
        let date = unsafe { PgRef::from_raw(node.cast()) };
        Facts::NONE.has_date_in(date, Range::new(low.into(), high.into()), false)
    })
}
/// # Safety
/// `node` is null or a live node.
pub(super) unsafe extern "C" fn agg_int_const_in(node: *mut PgNode, low: i64, high: i64, null_ok: bool) -> bool {
    // SAFETY: the caller gives a live node.
    ile_pg_entry!(false, {
        Ok(is_constant_in(unsafe { PgRef::from_raw(node.cast()) }, Range::new(low, high), null_ok))
    })
}
