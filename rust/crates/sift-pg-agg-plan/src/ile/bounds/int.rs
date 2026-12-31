//! The values of integer expressions.

use super::{Expr, Facts, Found, Item, List, Range, Values, constant, pair, stored};
use sift_abi::pg::{FIRST_NORMAL_OID, INT2OID, INT4OID, INT8OID};
use sift_agg_exec::bounds::{DATES, IntOp, extract_date_field};
use sift_host::SiftError;
use sift_pg_base::pg::borrow::PgRef;
use sift_pg_base::pg::{exprs, planner};
use sift_pg_sys::pg::{
    self as sys, F_CHAR_LENGTH_TEXT, F_CHARACTER_LENGTH_TEXT, F_EXTRACT_TEXT_DATE, F_GENERATE_SERIES_INT4_INT4,
    F_GENERATE_SERIES_INT4_INT4_INT4, F_GENERATE_SERIES_INT8_INT8, F_GENERATE_SERIES_INT8_INT8_INT8, F_INT4_INT2,
    F_INT4_NUMERIC, F_INT8_INT2, F_INT8_INT4, F_LENGTH_BPCHAR, F_LENGTH_TEXT, F_OCTET_LENGTH_TEXT, MaxAllocSize,
};

const INTEGERS: [u32; 3] = [INT2OID, INT4OID, INT8OID];

/// Whether the expression is an integer constant in the range.
pub(in crate::ile) fn is_constant_in(expr: Expr<'_>, range: Range, null_ok: bool) -> bool {
    let widened = expr.and_then(PgRef::cast::<sys::FuncExpr>).filter(|call| call.funcid() == F_INT8_INT4);
    let value = widened.map_or(expr, |call| call.args().get(0)).and_then(|node| stored(node, &[INT4OID, INT8OID]));
    value.is_some_and(|value| if value.is_empty() { null_ok } else { value.within(range) })
}
/// Whether a call of `generate_series` may raise: its step may be zero, or its values are no integers.
pub(in crate::ile) fn series_raises(args: List<'_>) -> Found {
    if !matches!(exprs::type_of(args.get(0))?, INT4OID | INT8OID) {
        return Ok(true);
    }
    let is_step_in = |low, high| is_constant_in(args.get(2), Range::new(low, high), false);
    Ok(args.len() == 3 && !is_step_in(1, i64::MAX) && !is_step_in(i64::MIN, -1))
}

/// The items of a constant array of integers.
fn item_range(array: Item<'_>) -> Values {
    let Some(array) = array.cast::<sys::Const>().filter(|array| !array.constisnull()) else { return Ok(None) };
    Ok(exprs::integer_items(array)?
        .map(|items| items.into_iter().flatten().fold(Range::EMPTY, |all, item| all.hull(Range::of(item)))))
}

impl<'a> Facts<'a> {
    fn operator_range(self, op: IntOp, args: List<'a>) -> Values {
        let (left, right) = (args.get(0), args.get(1));
        if op == IntOp::Remainder {
            let divisor = exprs::integer(right);
            let most = divisor.filter(|&divisor| divisor != 0).and_then(i64::checked_abs);
            return Ok(most.map(|most| Range::new(1 - most, most - 1)));
        }
        let Some(a) = self.int_range(left)? else { return Ok(None) };
        if op.is_unary() {
            return Ok(op.results(a, a));
        }
        let Some(b) = self.int_range(right)? else { return Ok(None) };
        let is_same = op == IntOp::Subtract && exprs::equal(left, right)? && !planner::is_volatile(left)?;
        Ok(if is_same { Some(Range::of(0)) } else { op.results(a, b) })
    }

    fn call_range(self, function: u32, args: List<'a>) -> Values {
        if function >= FIRST_NORMAL_OID || !(1..=3).contains(&args.len()) {
            return Ok(None);
        }
        match function {
            F_GENERATE_SERIES_INT4_INT4
            | F_GENERATE_SERIES_INT4_INT4_INT4
            | F_GENERATE_SERIES_INT8_INT8
            | F_GENERATE_SERIES_INT8_INT8_INT8 => {
                let end = |at| args.get(at).and_then(|node| stored(node, &INTEGERS)).map(or_zero);
                Ok(end(0).zip(end(1)).map(|(from, to)| from.hull(to)))
            }
            F_INT8_INT4 | F_INT8_INT2 | F_INT4_INT2 => self.int_range(args.get(0)),
            F_LENGTH_TEXT | F_CHAR_LENGTH_TEXT | F_CHARACTER_LENGTH_TEXT | F_OCTET_LENGTH_TEXT | F_LENGTH_BPCHAR => {
                Ok(Some(Range::new(0, MaxAllocSize as i64)))
            }
            _ => {
                if function == F_INT4_NUMERIC
                    && let Some(results) = self.extracted_range(args)?
                {
                    return Ok(Some(results));
                }
                let name = exprs::function_name(function)?;
                name.and_then(|name| IntOp::parse(&name)).map_or(Ok(None), |(op, _)| self.operator_range(op, args))
            }
        }
    }

    /// The values that the integer expression can have; `None` for one of another type.
    fn int_range(self, expr: Expr<'a>) -> Values {
        let Some(node) = expr.and_then(exprs::unrelabeled) else { return Ok(None) };
        if let Some(column) = node.cast::<sys::Var>() {
            let Some(mut range) = Range::of_type(column.vartype()) else { return Ok(None) };
            let cells = self.cells(column).map_or(Ok(None), |cells| cells.hull(|cell| Ok(stored(cell, &INTEGERS))))?;
            let series = self.series(column);
            let series = series.map_or(Ok(None), |call| Facts::NONE.call_range(call.funcid(), call.args()))?;
            for known in [cells.filter(|cells| !cells.is_empty()), series].into_iter().flatten() {
                range = range.meet(known);
            }
            for clause in self.conjuncts() {
                range = compared_range(clause, node)?.map_or(range, |known| range.meet(known));
            }
            return Ok((!range.is_empty()).then_some(range));
        }
        if let Some(value) = stored(node, &INTEGERS) {
            return Ok(Some(or_zero(value)));
        }
        let of_call = if let Some(call) = node.cast::<sys::FuncExpr>() {
            self.call_range(call.funcid(), call.args())?
        } else if let Some(call) = node.cast::<sys::OpExpr>() {
            self.call_range(exprs::function_of(call.opno(), call.opfuncid())?, call.args())?
        } else {
            None
        };
        Ok(of_call.or(Range::of_type(exprs::type_of(Some(node))?)))
    }

    /// Whether the result of a built-in integer operator may not fit in its type.
    pub(in crate::ile) fn overflows(self, function: &str, args: List<'a>) -> Found {
        let Some((op, greatest)) = IntOp::parse(function) else { return Ok(false) };
        if !matches!(op, IntOp::Add | IntOp::Subtract | IntOp::Multiply | IntOp::Negate | IntOp::Abs) {
            return Ok(false);
        }
        let results = self.operator_range(op, args)?;
        Ok(!results.is_some_and(|results| results.within(Range::new(-greatest - 1, greatest))))
    }

    /// Whether the expression is always `value`.
    pub(super) fn is_always(self, expr: Expr<'a>, value: i64) -> Found {
        Ok(expr.is_some()
            && !planner::is_volatile(expr)?
            && self.int_range(expr)?.is_some_and(|range| range.within(Range::of(value))))
    }

    /// The results of `extract(field from date)`, the only item of `args`.
    pub(in crate::ile) fn extracted_range(self, args: List<'a>) -> Values {
        let node = args.get(0).filter(|_| args.len() == 1).and_then(exprs::unrelabeled);
        let Some(call) = node
            .and_then(PgRef::cast::<sys::FuncExpr>)
            .filter(|call| call.funcid() == F_EXTRACT_TEXT_DATE && call.args().len() == 2)
        else {
            return Ok(None);
        };
        let field = constant(call.args().get(0)).map_or(Ok(None), exprs::text)?;
        let Some((results, of_finite)) = field.and_then(|field| extract_date_field(&field)) else { return Ok(None) };
        Ok((of_finite || self.has_date_in(call.args().get(1), DATES, false)?).then_some(results))
    }
}

fn or_zero(range: Range) -> Range {
    if range.is_empty() { Range::of(0) } else { range }
}

/// What `clause` tells about `column` when it compares it with constants.
fn compared_range(clause: Item<'_>, column: Item<'_>) -> Values {
    let is_column = |node| exprs::equal(Some(node), Some(column));
    if let Some(call) = clause.cast::<sys::ScalarArrayOpExpr>().filter(|call| call.use_or()) {
        let (Some(left), Some(array)) = (call.args().get(0), call.args().get(1)) else { return Ok(None) };
        if !is_column(left)? || operator_of(call.opno(), 0)? != Some(IntOp::Equal) {
            return Ok(None);
        }
        return Ok(item_range(array)?.filter(|items| !items.is_empty()));
    }
    let Some(call) = clause.cast::<sys::OpExpr>() else { return Ok(None) };
    let Some([left, right]) = pair(call) else { return Ok(None) };
    let (value, is_right) = if is_column(right)? { (left, true) } else { (right, false) };
    let Some(value) = exprs::integer(Some(value)) else { return Ok(None) };
    if !is_right && !is_column(left)? {
        return Ok(None);
    }
    let op = operator_of(call.opno(), call.opfuncid())?;
    Ok(op.and_then(|op| if is_right { op.commuted() } else { op }.matching(value)))
}
fn operator_of(operator: u32, known: u32) -> Result<Option<IntOp>, SiftError> {
    let function = exprs::function_of(operator, known)?;
    let name = if function < FIRST_NORMAL_OID { exprs::function_name(function)? } else { None };
    Ok(name.and_then(|name| IntOp::parse(&name)).map(|(op, _)| op))
}
