//! Key and count rewrites: offset-sum collapse, the proofs that `COUNT(x)` and `COUNT(DISTINCT x)` count rows, and
//! affine group keys.

use std::collections::BTreeSet;

use super::{
    FN_FLOAT8_FLOAT4, FN_INT2_NUMERIC, FN_INT4_INT2, FN_INT4_NUMERIC, FN_INT8_INT2, FN_INT8_INT4, FN_INT8_NUMERIC,
    FN_SUM_INT2, NT_CONST, NT_FUNC, NT_OP, NT_RELABEL, NT_VAR,
};
use sift_abi::pg::{FIRST_NORMAL_OID, INT2OID, INT4OID, INT8OID, TEXTOID, UUIDOID, VARCHAROID};
use sift_plan_ir::query::{
    reader::{ExprReader, NodeReader},
    records::Handle,
};

/// Strategy / class / derive constants verified against C headers by `rust-abi.py`.
pub const BTEQUAL_STRAT: u64 = 3;
pub use sift_abi::agg::{SAGG_C_I32, SAGG_C_TEXT};
pub(crate) const SVD_STRLEN: i32 = 1;
pub const SVD_URL_HOST: i32 = 2;
pub(crate) const SVD_EXTRACT: i32 = sift_abi::agg::DERIVE_EXTRACT as i32;
pub const SVD_CASE_STR: i32 = 4;
pub(crate) const SVD_ARITH: i32 = sift_abi::agg::DERIVE_ARITH as i32;
pub(crate) const SIFT_ARITH_COL: u8 = 0x10;
pub(crate) const SIFT_ARITH_CONST: u8 = 0x20;
pub(crate) const SIFT_ARITH_ADD: u8 = 0x30;
pub(crate) const SIFT_ARITH_SUB: u8 = 0x31;
pub(crate) const SIFT_ARITH_MUL: u8 = 0x32;
pub const SIFT_AGG_ELSE_BYTES: usize = 12;

/// A function name, and whether the function is one of `pg_catalog`.
#[derive(Clone, Debug, Default)]
pub struct FuncName {
    pub name: String,
    pub builtin: bool,
}

/// The expression reads and catalog facts that the key rewrites share.
pub trait ExprHost: ExprReader {
    /// The type and the collation of an expression.
    fn expr_type(&self, node: Self::Node) -> Result<(u32, u32), Self::Error>;
    fn func_name(&self, funcid: u32) -> Result<Option<FuncName>, Self::Error>;
    /// The function of operator `opno`, or 0.
    fn operator_func(&self, opno: u32) -> Result<u32, Self::Error>;
    fn deterministic(&self, collation: u32) -> Result<bool, Self::Error>;
    /// The argument of a binary coercion.
    fn relabel_arg(&self, node: Self::Node) -> Result<Self::Node, Self::Error>;
    /// The argument, result type and result collation of an input/output coercion.
    fn io_coercion(&self, node: Self::Node) -> Result<Option<(Self::Node, u32, u32)>, Self::Error>;
}

/// An aggregate call.
#[derive(Clone, Copy, Debug)]
pub struct AggHead<N> {
    pub funcid: u32,
    pub args: N,
    pub filtered: bool,
    pub ordered: bool,
    pub distinct: bool,
    /// The equality operator of the only `DISTINCT` column.
    pub distinct_eqop: Option<u32>,
}

/// A base relation of the planner.
#[derive(Clone, Copy, Debug)]
pub struct RelFacts<N> {
    pub relid: u32,
    pub relids: N,
    /// The columns that are `NOT NULL`.
    pub notnull: N,
}

#[derive(Clone, Copy, Debug)]
pub struct KeyColumn {
    pub attno: i32,
    pub opfamily: u32,
    pub collation: u32,
}

/// A unique index that holds for every row of its relation.
#[derive(Clone, Debug)]
pub struct UniqueIndex {
    pub columns: Vec<KeyColumn>,
    pub nulls_not_distinct: bool,
}

#[derive(Clone, Copy, Debug)]
pub struct JoinSupport {
    pub mergeable: bool,
    pub hashable: bool,
}

/// What the row count proofs read from the planner, and the expressions the rewrites build.
pub trait RewriteHost: ExprHost + NodeReader {
    type Planner: Copy;
    type Rel: Copy;

    fn aggregate(&self, node: Self::Node) -> Result<Option<AggHead<Self::Node>>, Self::Error>;
    fn strip_relabel(&self, node: Self::Node) -> Result<Self::Node, Self::Error>;
    fn copy(&self, node: Self::Node) -> Result<Self::Node, Self::Error>;
    /// `node` with each of its direct parts replaced by `f`.
    fn map_children(
        &self,
        node: Self::Node,
        f: impl FnMut(Self::Node) -> Result<Self::Node, Self::Error>,
    ) -> Result<Self::Node, Self::Error>;
    /// `SUM(x) + delta * COUNT(x)` in place of the sum `agg`, NULL over no rows.
    fn offset_sum(&self, agg: Self::Node, x: Self::Node, delta: i64) -> Result<Self::Node, Self::Error>;

    /// The table relation at range table index `relid`, and whether it is the only base relation.
    fn plain_relation(&self, planner: Self::Planner, relid: u32) -> Result<Option<(Self::Rel, bool)>, Self::Error>;
    fn relation(&self, rel: Self::Rel) -> Result<RelFacts<Self::Node>, Self::Error>;
    /// The restriction clauses of `rel`, each with its input collation.
    fn restrictions(&self, rel: Self::Rel) -> Result<Vec<(Self::Node, u32)>, Self::Error>;
    /// The join operator clauses of `rel` that hold above no outer join.
    fn join_clauses(&self, rel: Self::Rel) -> Result<Vec<Self::Node>, Self::Error>;
    fn unique_indexes(&self, rel: Self::Rel) -> Result<Vec<UniqueIndex>, Self::Error>;
    /// The members over `relids` of the equivalence classes that fix a value to a constant.
    fn fixed_members(
        &self,
        planner: Self::Planner,
        opfamily: u32,
        collation: u32,
        relids: Self::Node,
    ) -> Result<Vec<Self::Node>, Self::Error>;
    /// The group expressions that every grouping set keeps, each with its equality operator.
    fn grouped_exprs(&self, planner: Self::Planner) -> Result<Vec<(Self::Node, u32)>, Self::Error>;
    /// A copy of `var` that reads column `att` of the table at range table index `relid`.
    fn column_var(
        &self,
        planner: Self::Planner,
        var: Self::Node,
        relid: u32,
        att: i16,
    ) -> Result<Self::Node, Self::Error>;

    fn strict(&self, opno: u32) -> Result<bool, Self::Error>;
    /// The strategy of the operator in the operator family, or 0.
    fn strategy(&self, opno: u32, opfamily: u32) -> Result<u64, Self::Error>;
    fn join_support(&self, opno: u32, typid: u32) -> Result<JoinSupport, Self::Error>;
}

/// Tightens `[lo, hi]` so `x + delta` remains within the bounds of `INT4OID` or `INT8OID`.
pub fn affine_range(typid: u32, delta: i64, lo: i64, hi: i64) -> (i64, i64) {
    let (tmin, tmax) = if typid == INT4OID { (i64::from(i32::MIN), i64::from(i32::MAX)) } else { (i64::MIN, i64::MAX) };
    if delta > 0 {
        (lo, hi.min(tmax - delta))
    } else if delta < 0 {
        (lo.max(tmin - delta), hi)
    } else {
        (lo, hi)
    }
}

/// Checks whether a PostgreSQL function OID is an error-free 1:1 widening cast.
pub fn is_widen_cast(fnoid: u32) -> bool {
    matches!(
        fnoid,
        FN_INT4_INT2
            | FN_INT8_INT2
            | FN_INT8_INT4
            | FN_INT2_NUMERIC
            | FN_INT4_NUMERIC
            | FN_INT8_NUMERIC
            | FN_FLOAT8_FLOAT4
    )
}

/// Validates an int2 offset-sum `delta` stays inside `INT4` without overflow.
pub fn offset_sum_delta_valid(delta: i64) -> bool {
    delta <= i64::from(i32::MAX) - i64::from(i16::MAX) && delta >= i64::from(i32::MIN) - i64::from(i16::MIN)
}

pub(crate) fn tag<H: ExprReader>(host: &H, node: H::Node) -> Result<u64, H::Error> {
    Ok(host.node_info(node, false)?.tag)
}

pub(crate) fn func_named<H: ExprHost>(host: &H, funcid: u32, name: &str) -> Result<bool, H::Error> {
    Ok(host.func_name(funcid)?.is_some_and(|f| f.builtin && f.name == name))
}

/// The name of the function of operator `opno`, empty when it has none.
pub(crate) fn op_name<H: ExprHost>(host: &H, opno: u32) -> Result<String, H::Error> {
    let funcid = host.operator_func(opno)?;
    Ok(if funcid == 0 { String::new() } else { host.func_name(funcid)?.map_or_else(String::new, |f| f.name) })
}

/// The `x` and `delta` of an `int2` expression `x + delta` or `x - delta` with a constant `int4` `delta`.
fn offset_operand<H: ExprHost>(host: &H, expr: H::Node) -> Result<Option<(H::Node, i64)>, H::Error> {
    if tag(host, expr)? != NT_OP {
        return Ok(None);
    }
    let op = host.operator_fields(expr)?;
    let &[a0, a1] = host.items(op.args)?.as_slice() else {
        return Ok(None);
    };
    let (x, k, negate) = match (op_name(host, op.opno)?.as_str(), tag(host, a0)?, tag(host, a1)?) {
        ("int24pl", NT_VAR, NT_CONST) => (a0, a1, false),
        ("int42pl", NT_CONST, NT_VAR) => (a1, a0, false),
        ("int24mi", NT_VAR, NT_CONST) => (a0, a1, true),
        _ => return Ok(None),
    };
    let constant = host.const_fields(k)?;
    let raw = i64::from(constant.datum as i32);
    let delta = if negate { -raw } else { raw };
    let valid = !constant.is_null
        && host.expr_type(x)?.0 == INT2OID
        && host.var_fields(x)?.levelsup == 0
        && offset_sum_delta_valid(delta);
    Ok(valid.then_some((x, delta)))
}

/// `node` with every `SUM(int2_var +/- int4_const)` collapsed.
pub fn collapse_offset_sums<H: RewriteHost>(host: &H, node: H::Node) -> Result<H::Node, H::Error> {
    if node.is_null() {
        return Ok(node);
    }
    if let Some(agg) = host.aggregate(node)?
        && agg.funcid != FN_SUM_INT2
        && !agg.filtered
        && !agg.ordered
        && !agg.distinct
        && func_named(host, agg.funcid, "sum")?
        && let &[target] = host.items(agg.args)?.as_slice()
        && let Some((x, delta)) = offset_operand(host, host.target_fields(target)?.expr)?
    {
        return host.offset_sum(node, x, delta);
    }
    host.map_children(node, |child| collapse_offset_sums(host, child))
}

/// The variable that `e` maps injectively, and whether it goes through any mapping.
fn injective_var<H: ExprHost>(host: &H, mut e: H::Node) -> Result<Option<(H::Node, bool)>, H::Error> {
    let mut mapped = false;
    while !e.is_null() {
        match tag(host, e)? {
            NT_VAR => return Ok(Some((e, mapped))),
            NT_RELABEL => {
                let arg = host.relabel_arg(e)?;
                let collation = host.expr_type(e)?.1;
                if collation != 0 && collation != host.expr_type(arg)?.1 && !host.deterministic(collation)? {
                    return Ok(None);
                }
                e = arg;
            }
            NT_FUNC => {
                let func = host.function_fields(e)?;
                let &[arg] = host.items(func.args)?.as_slice() else {
                    return Ok(None);
                };
                if !is_widen_cast(func.funcid) {
                    return Ok(None);
                }
                e = arg;
            }
            _ => {
                let Some((arg, result, collation)) = host.io_coercion(e)? else {
                    return Ok(None);
                };
                if !matches!(host.expr_type(arg)?.0, INT2OID | INT4OID | INT8OID | UUIDOID)
                    || !matches!(result, TEXTOID | VARCHAROID)
                    || (collation != 0 && !host.deterministic(collation)?)
                {
                    return Ok(None);
                }
                e = arg;
            }
        }
        mapped = true;
    }
    Ok(None)
}

/// Whether `e` maps column `att` of relation `relid`, and if so through a mapping.
fn is_rel_var<H: ExprHost>(host: &H, e: H::Node, relid: u32, att: i16) -> Result<Option<bool>, H::Error> {
    let Some((var, mapped)) = injective_var(host, e)? else {
        return Ok(None);
    };
    let v = host.var_fields(var)?;
    Ok((v.levelsup == 0 && v.nullingrels.is_null() && v.varno == relid && v.attno == att).then_some(mapped))
}

/// The column of a unique key, and the relation it belongs to.
struct Column<'a, H: RewriteHost> {
    planner: Option<H::Planner>,
    rel: H::Rel,
    facts: &'a RelFacts<H::Node>,
    att: i16,
    opfamily: u32,
    collation: u32,
}

impl<H: RewriteHost> Column<'_, H> {
    /// Whether a restriction of the relation leaves the column one value.
    fn fixed_by_restriction(&self, host: &H) -> Result<bool, H::Error> {
        for (clause, input) in host.restrictions(self.rel)? {
            if tag(host, clause)? != NT_OP {
                continue;
            }
            let op = host.operator_fields(clause)?;
            let &[a0, a1] = host.items(op.args)?.as_slice() else {
                continue;
            };
            if !host.strict(op.opno)? {
                continue;
            }
            let (other, mapped) = if let Some(mapped) = is_rel_var(host, a0, self.facts.relid, self.att)? {
                (a1, mapped)
            } else if let Some(mapped) = is_rel_var(host, a1, self.facts.relid, self.att)? {
                (a0, mapped)
            } else {
                continue;
            };
            if host.contain_var(other)? || host.volatile(other)? {
                continue;
            }
            if !mapped
                && self.opfamily != 0
                && host.strategy(op.opno, self.opfamily)? == BTEQUAL_STRAT
                && (self.collation == 0 || input == self.collation)
            {
                return Ok(true);
            }
            if mapped && op.opno < FIRST_NORMAL_OID {
                let deterministic = input == self.collation || host.deterministic(input)?;
                let support = host.join_support(op.opno, host.expr_type(other)?.0)?;
                if deterministic && (support.mergeable || support.hashable) {
                    return Ok(true);
                }
            }
        }
        Ok(false)
    }

    /// Whether the column has one value in each group: restricted, equal to a constant or grouped by.
    fn fixed(&self, host: &H, nulls_not_distinct: bool) -> Result<bool, H::Error> {
        if self.fixed_by_restriction(host)? {
            return Ok(true);
        }
        let Some(planner) = self.planner else {
            return Ok(false);
        };
        for member in host.fixed_members(planner, self.opfamily, self.collation, self.facts.relids)? {
            if is_rel_var(host, member, self.facts.relid, self.att)? == Some(false) {
                return Ok(true);
            }
        }
        if !nulls_not_distinct && !host.bitmap_has(self.facts.notnull, i32::from(self.att))? {
            return Ok(false);
        }
        for (expr, eqop) in host.grouped_exprs(planner)? {
            let Some(mapped) = is_rel_var(host, expr, self.facts.relid, self.att)? else {
                continue;
            };
            let collation = host.expr_type(expr)?.1;
            let grouped = if mapped {
                collation == self.collation || host.deterministic(collation)?
            } else {
                eqop != 0
                    && host.strategy(eqop, self.opfamily)? == BTEQUAL_STRAT
                    && (self.collation == 0 || collation == self.collation)
            };
            if grouped {
                return Ok(true);
            }
        }
        Ok(false)
    }
}

/// Whether a unique index makes the values of the column of `key` apart in each group, under `eqop`.
fn unique_key<H: RewriteHost>(host: &H, key: Column<'_, H>, cast_noncoll: bool, eqop: u32) -> Result<bool, H::Error> {
    if eqop == 0 || !host.bitmap_has(key.facts.notnull, i32::from(key.att))? {
        return Ok(false);
    }
    'index: for index in host.unique_indexes(key.rel)? {
        let mut has_key = false;
        for column in &index.columns {
            if column.attno <= 0 {
                continue 'index;
            }
            if column.attno == i32::from(key.att) {
                has_key = (cast_noncoll && column.collation == 0)
                    || (host.strategy(eqop, column.opfamily)? == BTEQUAL_STRAT
                        && (column.collation == 0 || key.collation == column.collation));
                if !has_key {
                    continue 'index;
                }
            } else {
                let other =
                    Column { att: column.attno as i16, opfamily: column.opfamily, collation: column.collation, ..key };
                if !other.fixed(host, index.nulls_not_distinct)? {
                    continue 'index;
                }
            }
        }
        if has_key {
            return Ok(true);
        }
    }
    Ok(false)
}

/// The expression of the only argument of an aggregate.
fn only_arg<H: ExprReader>(host: &H, args: H::Node) -> Result<Option<H::Node>, H::Error> {
    match host.items(args)?.as_slice() {
        &[target] => Ok(Some(host.target_fields(target)?.expr)),
        _ => Ok(None),
    }
}

/// Whether `COUNT` over the argument of `agg` counts the rows.
pub fn count_counts_rows<H: RewriteHost>(
    host: &H,
    planner: Option<H::Planner>,
    agg: H::Node,
) -> Result<bool, H::Error> {
    let Some(agg) = host.aggregate(agg)? else {
        return Ok(false);
    };
    let arg = only_arg(host, agg.args)?.unwrap_or_default();
    if !arg.is_null() && tag(host, arg)? == NT_CONST {
        return Ok(!agg.distinct && !host.const_fields(arg)?.is_null);
    }
    let Some((x, mapped)) = injective_var(host, arg)? else {
        return Ok(false);
    };
    let v = host.var_fields(x)?;
    let Some(root) = planner.filter(|_| v.levelsup == 0 && v.nullingrels.is_null() && !agg.ordered && v.attno >= 0)
    else {
        return Ok(false);
    };
    let Some((rel, alone)) = host.plain_relation(root, v.varno)? else {
        return Ok(false);
    };
    let facts = host.relation(rel)?;
    if !agg.distinct {
        return Ok((!mapped && v.attno == 0) || host.bitmap_has(facts.notnull, i32::from(v.attno))?);
    }
    let Some(eqop) = agg.distinct_eqop.filter(|_| alone && v.attno > 0) else {
        return Ok(false);
    };
    let (arg_type, collation) = host.expr_type(arg)?;
    let key = Column { planner, rel, facts: &facts, att: v.attno, opfamily: 0, collation };
    unique_key(host, key, mapped && arg_type != host.expr_type(x)?.0, eqop)
}

/// Whether the `DISTINCT` column of `agg` is a unique key of `rel`.
pub fn distinct_key_of_row<H: RewriteHost>(host: &H, agg: H::Node, rel: H::Rel) -> Result<bool, H::Error> {
    let Some(agg) = host.aggregate(agg)? else {
        return Ok(false);
    };
    let (Some(arg0), Some(eqop)) = (only_arg(host, agg.args)?, agg.distinct_eqop) else {
        return Ok(false);
    };
    let arg = host.strip_relabel(arg0)?;
    if agg.ordered || arg.is_null() || tag(host, arg)? != NT_VAR {
        return Ok(false);
    }
    let v = host.var_fields(arg)?;
    let facts = host.relation(rel)?;
    if v.levelsup != 0 || v.varno != facts.relid || v.attno <= 0 {
        return Ok(false);
    }
    let collation = host.expr_type(arg0)?.1;
    let key = Column { planner: None, rel, facts: &facts, att: v.attno, opfamily: 0, collation };
    unique_key(host, key, false, eqop)
}

/// For `COUNT(x)` of a nullable side: `x` and the columns of its relation that an inner match implies, as a list.
pub fn count_present_vars<H: RewriteHost>(host: &H, planner: H::Planner, agg: H::Node) -> Result<H::Node, H::Error> {
    let none = H::Node::default();
    let Some(agg) = host.aggregate(agg)?.filter(|agg| !agg.distinct && !agg.ordered) else {
        return Ok(none);
    };
    let Some(x) = only_arg(host, agg.args)? else {
        return Ok(none);
    };
    if x.is_null() || tag(host, x)? != NT_VAR {
        return Ok(none);
    }
    let v = host.var_fields(x)?;
    if v.levelsup != 0 || v.nullingrels.is_null() || v.attno < 0 {
        return Ok(none);
    }
    let Some((rel, _)) = host.plain_relation(planner, v.varno)? else {
        return Ok(none);
    };
    let facts = host.relation(rel)?;
    if v.attno > 0 && !host.bitmap_has(facts.notnull, i32::from(v.attno))? {
        return Ok(none);
    }
    let mut present = BTreeSet::new();
    let mut member = -1;
    loop {
        member = host.bitmap_next(facts.notnull, member)?;
        if member < 0 {
            break;
        }
        if member > 0 {
            present.insert(member as i16);
        }
    }
    for clause in host.join_clauses(rel)? {
        let op = host.operator_fields(clause)?;
        let &[a0, a1] = host.items(op.args)?.as_slice() else {
            continue;
        };
        if !host.strict(op.opno)? || !host.join_support(op.opno, host.expr_type(a0)?.0)?.mergeable {
            continue;
        }
        for arg in [a0, a1] {
            if tag(host, arg)? == NT_VAR {
                let v = host.var_fields(arg)?;
                if v.varno == facts.relid && v.attno > 0 {
                    present.insert(v.attno);
                }
            }
        }
    }
    let mut vars = none;
    if v.attno > 0 {
        vars = host.append(vars, host.copy(x)?)?;
    }
    for att in present {
        vars = host.append(vars, host.column_var(planner, x, facts.relid, att)?)?;
    }
    Ok(vars)
}

/// The variable, offset and type of a group key `x + k` or `x - k` over `int4` or `int8`.
pub fn affine_of<H: ExprHost>(host: &H, e: H::Node) -> Result<Option<(H::Node, i64, u32)>, H::Error> {
    if e.is_null() || tag(host, e)? != NT_OP {
        return Ok(None);
    }
    let op = host.operator_fields(e)?;
    let &[x, k] = host.items(op.args)?.as_slice() else {
        return Ok(None);
    };
    if tag(host, x)? != NT_VAR || tag(host, k)? != NT_CONST {
        return Ok(None);
    }
    let plus = match op_name(host, op.opno)?.as_str() {
        "int4pl" | "int8pl" => true,
        "int4mi" | "int8mi" => false,
        _ => return Ok(None),
    };
    let constant = host.const_fields(k)?;
    let vtype = host.expr_type(x)?.0;
    if constant.is_null
        || host.var_fields(x)?.levelsup != 0
        || !matches!(vtype, INT4OID | INT8OID)
        || constant.typid != vtype
    {
        return Ok(None);
    }
    let mut delta = if vtype == INT4OID { i64::from(constant.datum as i32) } else { constant.datum as i64 };
    if !plus {
        if delta == i64::MIN || (vtype == INT4OID && delta == i64::from(i32::MIN)) {
            return Ok(None);
        }
        delta = -delta;
    }
    Ok(Some((x, delta, vtype)))
}
