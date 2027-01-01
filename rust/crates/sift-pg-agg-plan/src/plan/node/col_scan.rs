//! Which clauses of a columnar scan PostgreSQL's own index path can push down as scan keys.

use crate::pg::{NodeOpt, PlanIndexOpt, PlanRootOpt};
use sift_abi::pg::BOOLOID;
use sift_host::SiftError;
use sift_pg_base::pg::borrow::{PgListRef, PgRef};
use sift_pg_base::pg::exprs::{commutator, has_equality, in_opfamily, unrelabeled};
use sift_pg_base::pg::planner::varnos;
use sift_pg_sys::Node;
use sift_pg_sys::pg::{
    BoolExpr, BoolExprType, IndexOptInfo, NullTest, OpExpr, PlannerInfo, RowCompareExpr, ScalarArrayOpExpr, Var,
};

type Expr<'a> = PgRef<'a, Node>;

struct IndexScanKeys<'a> {
    root: Option<PgRef<'a, PlannerInfo>>,
    index: PgRef<'a, IndexOptInfo>,
    relid: u32,
}

struct ScanClauseColumn<'a> {
    var: PgRef<'a, Var>,
    key: usize,
}

impl<'a> IndexScanKeys<'a> {
    fn column(&self, expr: Option<Expr<'a>>) -> Option<ScanClauseColumn<'a>> {
        let var = expr.and_then(unrelabeled)?.cast::<Var>()?;
        if var.varno() as u32 != self.relid || var.varlevelsup() != 0 || var.varattno() <= 0 {
            return None;
        }
        let keys = self.index.key_columns();
        let att = i32::from(var.varattno());
        let key = (0..self.index.nkeycolumns() as usize).rev().find(|&k| keys.get(k) == Some(att))?;
        Some(ScanClauseColumn { var, key })
    }

    fn reads_rel(&self, expr: Option<Expr<'a>>) -> Result<bool, SiftError> {
        expr.map_or(Ok(false), |expr| Ok(varnos(self.root, expr)?.contains(self.relid)))
    }

    fn in_family(&self, key: usize, opno: u32) -> Result<bool, SiftError> {
        self.index.key_opfamilies().get(key).map_or(Ok(false), |family| in_opfamily(opno, family))
    }

    /// An operator outside the family still becomes a key when the family cannot compare the column for equality.
    fn pushes(&self, column: &ScanClauseColumn<'a>, opno: u32) -> Result<bool, SiftError> {
        let Some(family) = self.index.key_opfamilies().get(column.key) else { return Ok(false) };
        Ok((opno != 0 && in_opfamily(opno, family)?) || !has_equality(family, column.var.vartype())?)
    }

    fn takes(&self, clause: Expr<'a>) -> Result<bool, SiftError> {
        if clause.cast::<Var>().is_some() {
            return Ok(self.is_bool_column(Some(clause)));
        }
        if let Some(expr) = clause.cast::<BoolExpr>() {
            return self.takes_bool(expr);
        }
        if let Some(rows) = clause.cast::<RowCompareExpr>() {
            return self.takes_rows(rows);
        }
        if let Some(test) = clause.cast::<NullTest>() {
            return Ok(!test.argisrow() && self.column(test.arg()).is_some());
        }
        if let Some(op) = clause.cast::<OpExpr>() {
            return self.takes_operator(op);
        }
        clause.cast::<ScalarArrayOpExpr>().map_or(Ok(false), |array| self.takes_array(array))
    }

    fn is_bool_column(&self, expr: Option<Expr<'a>>) -> bool {
        self.column(expr).is_some_and(|column| column.var.vartype() == BOOLOID)
    }

    fn takes_bool(&self, expr: PgRef<'a, BoolExpr>) -> Result<bool, SiftError> {
        let args: PgListRef<'a, Node> = expr.args();
        if expr.boolop() == BoolExprType::NOT_EXPR {
            return Ok(args.len() == 1 && self.is_bool_column(args.get(0)));
        }
        for arg in args.iter() {
            if !arg.map_or(Ok(false), |arg| self.takes(arg))? {
                return Ok(false);
            }
        }
        Ok(!args.is_empty())
    }

    fn takes_rows(&self, rows: PgRef<'a, RowCompareExpr>) -> Result<bool, SiftError> {
        let (args, ops) = (rows.largs(), rows.opnos());
        if args.is_empty() || args.len() != ops.len() {
            return Ok(false);
        }
        for (arg, opno) in args.iter().zip(ops.iter()) {
            let Some(column) = self.column(arg) else { return Ok(false) };
            if !self.in_family(column.key, opno)? {
                return Ok(false);
            }
        }
        Ok(true)
    }

    fn takes_operator(&self, op: PgRef<'a, OpExpr>) -> Result<bool, SiftError> {
        let args = op.args();
        if args.len() != 2 {
            return Ok(false);
        }
        let (left, right) = (args.get(0), args.get(1));
        if let Some(column) = self.column(left)
            && !self.reads_rel(right)?
            && self.pushes(&column, op.opno())?
        {
            return Ok(true);
        }
        let Some(column) = self.column(right) else { return Ok(false) };
        Ok(!self.reads_rel(left)? && self.pushes(&column, commutator(op.opno())?)?)
    }

    fn takes_array(&self, array: PgRef<'a, ScalarArrayOpExpr>) -> Result<bool, SiftError> {
        let args = array.args();
        if !array.use_or() || args.len() != 2 {
            return Ok(false);
        }
        let Some(column) = self.column(args.get(0)) else { return Ok(false) };
        Ok(!self.reads_rel(args.get(1))? && self.in_family(column.key, array.opno())?)
    }
}

pub fn sift_rs_col_scan_opfamily_clause(
    root: PlanRootOpt<'_>,
    ix: PlanIndexOpt<'_>,
    clause: NodeOpt<'_>,
    relid: u32,
) -> Result<bool, SiftError> {
    // SAFETY: the planner's records, which the handles name, live for this call.
    let (root, index, clause) = unsafe {
        (
            root.and_then(|root| PgRef::from_raw(root.as_ptr().cast())),
            ix.and_then(|ix| PgRef::from_raw(ix.as_ptr().cast())),
            clause.and_then(|clause| PgRef::from_raw(clause.as_ptr().cast())),
        )
    };
    let (Some(index), Some(clause)) = (index, clause) else { return Ok(false) };
    IndexScanKeys { root, index, relid }.takes(clause)
}
