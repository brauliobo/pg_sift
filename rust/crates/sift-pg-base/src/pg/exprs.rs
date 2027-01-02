//! Safe calls of PostgreSQL on borrowed expressions. A new node lives in the current memory context.

use super::borrow::{PgListRef, PgOidList, PgRef};
use super::planner::{live, raw, raw_list, raw_node};
use super::{externs, guard};
use crate::guard::opt_slice;
use core::ffi::{CStr, c_int};
use core::ptr;
use sift_abi::pg::{BOOLOID, INT2OID, INT4OID, INT8OID, INTERVALOID, TEXTOID};
use sift_host::SiftError;
use sift_pg_sys::Node;
use sift_pg_sys::pg::{self as sys, NodeTag};

type Expr<'a> = PgRef<'a, Node>;
type List<'a> = PgListRef<'a, Node>;

/// The type of the values of an expression; 0 for an absent one.
#[inline]
pub fn type_of(expr: Option<Expr<'_>>) -> Result<u32, SiftError> {
    let Some(node) = expr else { return Ok(0) };
    if let Some(vt) = leaf_value_type(node) {
        return Ok(vt.typid);
    }
    let known = match node.tag() {
        NodeTag::T_OpExpr => node.cast::<sys::OpExpr>().map(PgRef::<sys::OpExpr>::opresulttype),
        NodeTag::T_FuncExpr => node.cast::<sys::FuncExpr>().map(PgRef::<sys::FuncExpr>::funcresulttype),
        NodeTag::T_Aggref => node.cast::<sys::Aggref>().map(PgRef::<sys::Aggref>::aggtype),
        NodeTag::T_BoolExpr | NodeTag::T_NullTest | NodeTag::T_BooleanTest | NodeTag::T_ScalarArrayOpExpr => {
            Some(BOOLOID)
        }
        _ => None,
    };
    match known {
        Some(known) => Ok(known),
        None => Ok(node.expr_type()?),
    }
}

/// The expression below the casts that change only its type name.
pub fn unrelabeled(mut expr: Expr<'_>) -> Option<Expr<'_>> {
    while let Some(cast) = expr.cast::<sys::RelabelType>() {
        expr = cast.arg()?;
    }
    Some(expr)
}

/// The value of an integer constant that is not NULL.
pub fn integer(expr: Option<Expr<'_>>) -> Option<i64> {
    let constant = expr?.cast::<sys::Const>()?;
    let value = constant.value()?;
    match constant.consttype() {
        INT2OID => Some(i64::from(value as i16)),
        INT4OID => Some(i64::from(value as i32)),
        INT8OID => Some(value as i64),
        _ => None,
    }
}

pub fn text_bytes(value: sys::Datum) -> Result<Vec<u8>, SiftError> {
    // SAFETY: a text value is a varlena, and its packed bytes live in the current memory context.
    unsafe {
        let packed = guard(|| super::server::pg_detoast_datum_packed(value as *mut _))?;
        let mut len = 0;
        let start = externs::sift_f2e_pg_varlena_bytes(packed.cast(), &raw mut len);
        Ok(opt_slice(start.cast::<u8>(), len as usize).to_vec())
    }
}
fn string_of(value: sys::Datum) -> Result<String, SiftError> {
    Ok(String::from_utf8_lossy(&text_bytes(value)?).into_owned())
}
fn text_value(constant: PgRef<'_, sys::Const>) -> Option<sys::Datum> {
    constant.value().filter(|_| constant.consttype() == TEXTOID)
}
/// The value of a constant of type text that is not NULL.
pub fn text(constant: PgRef<'_, sys::Const>) -> Result<Option<String>, SiftError> {
    text_value(constant).map(string_of).transpose()
}
/// A string node with the value of a constant of type text that is not NULL.
pub fn text_node<'a>(constant: PgRef<'a, sys::Const>) -> Result<Option<Expr<'a>>, SiftError> {
    let Some(value) = text_value(constant) else { return Ok(None) };
    // SAFETY: the constant is of type text, and the new node lives in the current memory context.
    unsafe { live(guard(|| sys::makeString(sys::text_to_cstring(value as *const _)))?).map(Some) }
}

/// The type, its modifier and the collation of the values of an expression.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ValueType {
    pub typid: u32,
    pub typmod: i32,
    pub collation: u32,
}
#[inline]
fn leaf_value_type(expr: Expr<'_>) -> Option<ValueType> {
    let (typid, typmod, collation) = match expr.tag() {
        NodeTag::T_Var => expr.cast::<sys::Var>().map(|v| (v.vartype(), v.vartypmod(), v.varcollid()))?,
        NodeTag::T_Const => expr.cast::<sys::Const>().map(|c| (c.consttype(), c.consttypmod(), c.constcollid()))?,
        NodeTag::T_Param => expr.cast::<sys::Param>().map(|p| (p.paramtype(), p.paramtypmod(), p.paramcollid()))?,
        _ => return None,
    };
    Some(ValueType { typid, typmod, collation })
}
#[inline]
pub fn value_type(expr: Expr<'_>) -> Result<ValueType, SiftError> {
    if let Some(vt) = leaf_value_type(expr) {
        return Ok(vt);
    }
    let node = raw(expr);
    // SAFETY: the expression is live.
    Ok(guard(|| unsafe {
        ValueType { typid: sys::exprType(node), typmod: sys::exprTypmod(node), collation: sys::exprCollation(node) }
    })?)
}
pg_reads! {
    pub fn returns_set(expr: Expr<'_>) -> bool = expression_returns_set(raw(expr));
    pub fn commutator(operator: u32) -> u32 = get_commutator(operator);
    pub fn in_opfamily(operator: u32, family: u32) -> bool = op_in_opfamily(operator, family);
    pub fn element_type(array: u32) -> u32 = get_element_type(array);
    pub fn array_type(element: u32) -> u32 = get_array_type(element);
    pub fn calls_nonstrict(expr: Option<Expr<'_>>) -> bool = contain_nonstrict_functions(raw_node(expr));
    pub fn check_stack() -> () = check_stack_depth();
    fn deterministic(oid: u32) -> bool = get_collation_isdeterministic(oid);
    fn opcode(oid: u32) -> u32 = get_opcode(oid);
    fn opfamily_member(family: u32, typid: u32, strat: i16) -> u32 = get_opfamily_member(family, typid, typid, strat);
    fn change_var_nodes(expr: Expr<'_>, target: u32) -> () = ChangeVarNodes(raw(expr).cast(), 1, target as c_int, 0);
    pub fn may_read(query: PgRef<'_, sys::Query>) -> bool =
        ExecCheckPermissions(raw_list(query.rtable()), raw_list(query.rteperminfos()), false);
}
pg_live! {
    pub fn copy(expr: Expr<'_>) -> Expr<'_> = copyObjectImpl(raw(expr).cast());
    pub fn folded(expr: Expr<'_>) -> Expr<'_> = eval_const_expressions(ptr::null_mut(), raw(expr).cast());
    pub fn call<'a>(function: u32, result: u32, args: List<'a>, collation: u32, input_collation: u32) -> PgRef<'a, sys::FuncExpr> =
        makeFuncExpr(function, result, raw_list(args), collation, input_collation, sys::CoercionForm::COERCE_EXPLICIT_CALL);
    fn make_and<'a>(items: List<'a>) -> Expr<'a> = make_andclause(raw_list(items));
    fn make_var<'a>(column: i16, typid: u32, typmod: i32, collation: u32) -> Expr<'a> =
        makeVar(sys::INDEX_VAR, column, typid, typmod, collation, 0);
}

/// Whether the B-tree family compares two values of the type for equality.
pub fn has_equality(family: u32, typid: u32) -> Result<bool, SiftError> {
    Ok(opfamily_member(family, typid, sys::BTEqualStrategyNumber as i16)? != 0)
}
#[inline]
pub fn is_deterministic(collation: u32) -> Result<bool, SiftError> {
    Ok(matches!(collation, 0 | 950 | 951) || deterministic(collation)?)
}
/// Whether the node itself gives and compares strings only with deterministic collations.
#[inline]
pub fn is_deterministic_node(expr: Expr<'_>) -> Result<bool, SiftError> {
    if matches!(
        expr.tag(),
        NodeTag::T_List
            | NodeTag::T_TargetEntry
            | NodeTag::T_CaseWhen
            | NodeTag::T_BoolExpr
            | NodeTag::T_NullTest
            | NodeTag::T_BooleanTest
    ) {
        return Ok(true);
    }
    if let Some(vt) = leaf_value_type(expr) {
        return is_deterministic(vt.collation);
    }
    let node = raw(expr);
    // SAFETY: the expression is live.
    let (result, input) = guard(|| unsafe { (sys::exprCollation(node), sys::exprInputCollation(node)) })?;
    Ok(is_deterministic(result)? && is_deterministic(input)?)
}
pub fn is_array(typid: u32) -> Result<bool, SiftError> {
    Ok(element_type(typid)? != 0)
}
/// A column of the row that a scan gives to its expressions.
pub fn scan_column<'a>(column: i16, value: ValueType) -> Result<Expr<'a>, SiftError> {
    make_var(column, value.typid, value.typmod, value.collation)
}

/// The items of an AND or of a list, below each other AND and list; an expression of another kind is its only item.
pub fn conjuncts<'a>(expr: Option<Expr<'a>>, items: &mut Vec<Expr<'a>>) {
    let Some(node) = expr else { return };
    match node.list().or_else(|| and_args(node)) {
        Some(list) => list.iter().for_each(|item| conjuncts(item, items)),
        None => items.push(node),
    }
}
/// The arguments of an AND.
pub fn and_args(expr: Expr<'_>) -> Option<List<'_>> {
    expr.cast::<sys::BoolExpr>()
        .filter(|node| node.boolop() == sys::BoolExprType::AND_EXPR)
        .map(PgRef::<sys::BoolExpr>::args)
}

/// The conditions of a WHERE clause; none for one that is always true.
pub fn implicit_ands(quals: Expr<'_>) -> Vec<Expr<'_>> {
    let is_true = |quals: Expr<'_>| quals.cast::<sys::Const>().and_then(PgRef::<sys::Const>::value) == Some(1);
    match quals.list().or_else(|| and_args(quals)) {
        Some(items) => items.iter().flatten().collect(),
        None if is_true(quals) => Vec::new(),
        None => vec![quals],
    }
}

/// What the target list computes for a sort or group clause.
pub fn sorted_expr<'a>(
    clause: PgRef<'_, sys::SortGroupClause>,
    targets: List<'a>,
) -> Result<Option<Expr<'a>>, SiftError> {
    let mut targets = targets.of::<sys::TargetEntry>();
    let found = targets.find(|target| target.ressortgroupref() == clause.tle_sort_group_ref());
    found
        .map(PgRef::<sys::TargetEntry>::expr)
        .ok_or_else(|| SiftError::invariant("a sorted expression is not in the target list"))
}

pub fn list_of<'a>(items: &[Expr<'a>]) -> Result<List<'a>, SiftError> {
    // SAFETY: the items are live, and so is the new list.
    unsafe {
        let list = guard(|| items.iter().fold(ptr::null_mut(), |list, &item| sys::lappend(list, raw(item).cast())))?;
        Ok(PgListRef::from_raw(list.cast()))
    }
}
/// `None` for no items.
pub fn conjunction<'a>(items: &[Expr<'a>]) -> Result<Option<Expr<'a>>, SiftError> {
    if items.len() < 2 {
        return Ok(items.first().copied());
    }
    make_and(list_of(items)?).map(Some)
}
/// A copy of an expression over the first range table entry that reads the entry `target` instead.
pub fn copied_to_entry(expr: Expr<'_>, target: u32) -> Result<Expr<'_>, SiftError> {
    let copied = copy(expr)?;
    change_var_nodes(copied, target)?;
    Ok(copied)
}
/// An external parameter of the type of `expr`.
pub fn parameter_for(expr: Expr<'_>, number: i32) -> Result<Expr<'_>, SiftError> {
    // SAFETY: the expression is live; the new node is zeroed, as every node starts.
    unsafe {
        live(guard(|| {
            let (node, expr) = (sys::newNode::<sys::Param>(NodeTag::T_Param), raw(expr).cast());
            (*node).paramkind = sys::ParamKind::PARAM_EXTERN;
            (*node).paramid = number;
            (*node).paramtype = sys::exprType(expr);
            (*node).paramtypmod = sys::exprTypmod(expr);
            (*node).paramcollid = sys::exprCollation(expr);
            (*node).location = -1;
            node
        })?)
    }
}
/// The function of an operator call; the planner sets it only in the expressions it has seen.
pub fn function_of(operator: u32, known: u32) -> Result<u32, SiftError> {
    if known != 0 { Ok(known) } else { opcode(operator) }
}
fn oids(list: Option<PgRef<'_, sys::List>>) -> Result<Vec<u32>, SiftError> {
    let Some(list) = list else { return Ok(Vec::new()) };
    // SAFETY: the caller hands over a newly allocated list of OIDs.
    unsafe {
        let oids = PgOidList::from_raw(list.as_ptr().cast()).iter().collect();
        guard(|| sys::list_free(list.as_ptr()))?;
        Ok(oids)
    }
}
/// The operator families in which a merge join can use the operator.
pub fn merge_families(operator: u32) -> Result<Vec<u32>, SiftError> {
    // SAFETY: the catalog lookup takes any OID and gives a new list.
    oids(unsafe { PgRef::from_raw(guard(|| sys::get_mergejoin_opfamilies(operator))?) })
}
/// The relation and every relation below it, which stay locked for reads; none when it has no child.
pub fn relation_tree(relid: u32) -> Result<Vec<u32>, SiftError> {
    let lock = sys::AccessShareLock as c_int;
    // SAFETY: the catalog lookups take any OID and give a new list.
    oids(unsafe {
        PgRef::from_raw(guard(|| {
            if sys::has_subclass(relid) {
                sys::find_all_inheritors(relid, lock, ptr::null_mut())
            } else {
                ptr::null_mut()
            }
        })?)
    })
}
/// Whether two expressions are the same but for their place in the text of the query.
#[inline]
pub fn equal(a: Option<Expr<'_>>, b: Option<Expr<'_>>) -> Result<bool, SiftError> {
    let (Some(a), Some(b)) = (a, b) else {
        return Ok(a.is_none() && b.is_none());
    };
    if a.as_ptr() == b.as_ptr() {
        return Ok(true);
    }
    if a.tag() != b.tag() {
        return Ok(false);
    }
    match a.tag() {
        NodeTag::T_Var => {
            if let (Some(va), Some(vb)) = (a.cast::<sys::Var>(), b.cast::<sys::Var>())
                && va.varnullingrels().is_empty()
                && vb.varnullingrels().is_empty()
            {
                return Ok(va.varno() == vb.varno()
                    && va.varattno() == vb.varattno()
                    && va.vartype() == vb.vartype()
                    && va.vartypmod() == vb.vartypmod()
                    && va.varcollid() == vb.varcollid()
                    && va.varlevelsup() == vb.varlevelsup());
            }
        }
        NodeTag::T_Const => {
            if let (Some(ca), Some(cb)) = (a.cast::<sys::Const>(), b.cast::<sys::Const>()) {
                if ca.constisnull() != cb.constisnull()
                    || ca.consttype() != cb.consttype()
                    || ca.consttypmod() != cb.consttypmod()
                    || ca.constcollid() != cb.constcollid()
                    || ca.constlen() != cb.constlen()
                    || ca.constbyval() != cb.constbyval()
                {
                    return Ok(false);
                }
                if ca.constisnull() {
                    return Ok(true);
                }
                if ca.constbyval() {
                    return Ok(ca.value() == cb.value());
                }
            }
        }
        _ => {}
    }
    // SAFETY: the expressions are live.
    Ok(guard(|| unsafe { sys::equal(raw(a).cast(), raw(b).cast()) })?)
}
/// Whether two constants have the same value; NULL is equal only to NULL.
pub fn same_value(a: PgRef<'_, sys::Const>, b: PgRef<'_, sys::Const>) -> Result<bool, SiftError> {
    let (Some(left), Some(right)) = (a.value(), b.value()) else { return Ok(a.constisnull() == b.constisnull()) };
    let collation = if a.constcollid() == 0 { sys::DEFAULT_COLLATION_OID } else { a.constcollid() };
    // SAFETY: the values are of the type of the constants, and the type cache entry lives as long as the backend.
    Ok(guard(|| unsafe {
        let kind = sys::lookup_type_cache(a.consttype(), sys::TYPECACHE_EQ_OPR_FINFO as c_int);
        if (*kind).eq_opr_finfo.fn_oid == 0 {
            return sys::datum_image_eq(left, right, a.constbyval(), a.constlen());
        }
        sys::FunctionCall2Coll(&raw mut (*kind).eq_opr_finfo, collation, left, right) & 0xFF != 0
    })?)
}
/// Whether the constants of both lists have the same values, up to the end of the shorter one.
pub fn same_values(a: List<'_>, b: List<'_>) -> Result<bool, SiftError> {
    for (a, b) in a.of::<sys::Const>().zip(b.of::<sys::Const>()) {
        if !same_value(a, b)? {
            return Ok(false);
        }
    }
    Ok(true)
}
/// `None` when there is no such function.
pub fn function_name(function: u32) -> Result<Option<String>, SiftError> {
    // SAFETY: the catalog lookup takes any OID and gives a new string, or null.
    unsafe {
        let name = guard(|| sys::get_func_name(function))?;
        let owned = (!name.is_null()).then(|| CStr::from_ptr(name).to_string_lossy().into_owned());
        if owned.is_some() {
            guard(|| sys::pfree(name.cast()))?;
        }
        Ok(owned)
    }
}
/// The date of `CURRENT_DATE`; `None` outside a transaction.
pub fn current_date() -> Result<Option<i32>, SiftError> {
    // SAFETY: the calls read only the state of this backend.
    Ok(guard(|| unsafe { sys::IsTransactionState().then(|| sys::GetSQLCurrentDate()) })?)
}
/// `None` for NULL and for a constant of another type.
pub fn interval(constant: PgRef<'_, sys::Const>) -> Option<sys::Interval> {
    let value = constant.value().filter(|_| constant.consttype() == INTERVALOID)?;
    // SAFETY: a value of this type points to an interval, which lives with the constant.
    Some(unsafe { *(value as *const sys::Interval) })
}

/// An end of a range; its value has the type of the elements.
#[derive(Clone, Copy, Debug)]
pub struct RangeEnd {
    pub value: sys::Datum,
    pub inclusive: bool,
}
/// The ends of a range; `None` for one that is not bounded.
#[derive(Clone, Copy, Debug)]
pub struct RangeEnds {
    pub is_empty: bool,
    pub low: Option<RangeEnd>,
    pub high: Option<RangeEnd>,
}
/// The value of a constant range of elements of type `element`; `None` for NULL and for a constant of another type.
pub fn range(constant: PgRef<'_, sys::Const>, element: u32) -> Result<Option<RangeEnds>, SiftError> {
    let Some(value) = constant.value() else { return Ok(None) };
    // SAFETY: the type cache tells that the value is a range of these elements, which are passed by value or copied.
    let ends = guard(|| unsafe {
        let kind = sys::lookup_type_cache(constant.consttype(), sys::TYPECACHE_RANGE_INFO as c_int);
        if (*kind).rngelemtype.is_null() || (*(*kind).rngelemtype).type_id != element {
            return None;
        }
        let mut is_empty = false;
        let mut low = sys::RangeBound { val: 0, infinite: false, inclusive: false, lower: true };
        let mut high = sys::RangeBound { lower: false, ..low };
        let range = sys::pg_detoast_datum(value as *mut _).cast();
        sys::range_deserialize(kind, range, &raw mut low, &raw mut high, &raw mut is_empty);
        Some((is_empty, [low, high]))
    })?;
    let end = |end: sys::RangeBound| (!end.infinite).then_some(RangeEnd { value: end.val, inclusive: end.inclusive });
    Ok(ends.map(|(is_empty, [low, high])| RangeEnds { is_empty, low: end(low), high: end(high) }))
}
/// The different values of a constant integer or array of integers in order; none for NULL and for other types.
pub fn integer_keys(constant: PgRef<'_, sys::Const>) -> Result<Vec<i64>, SiftError> {
    if let Some(key) = integer(Some(constant.node())) {
        return Ok(vec![key]);
    }
    let mut keys: Vec<_> = integer_items(constant)?.into_iter().flatten().flatten().collect();
    keys.sort_unstable();
    keys.dedup();
    Ok(keys)
}
/// The number of values in a constant, or of different ones in a constant array; NULL is none.
pub fn distinct_items(constant: PgRef<'_, sys::Const>) -> Result<i32, SiftError> {
    let Some(value) = constant.value() else { return Ok(0) };
    let kind = element_type(constant.consttype())?;
    if kind == 0 {
        return Ok(1);
    }
    // SAFETY: the constant is an array. The layout comes from its element type.
    unsafe {
        let super::planner::ArrayValues { values: items, nulls, count, len, by_value } =
            super::planner::array_values(value)?;
        Ok(guard(|| {
            let (items, nulls) = (opt_slice(items, count as usize), opt_slice(nulls, count as usize));
            let same = |a: usize, b: usize| sys::datumIsEqual(items[a], items[b], by_value, len);
            let is_new = |&at: &usize| !nulls[at] && !(0..at).any(|before| !nulls[before] && same(at, before));
            (0..items.len()).filter(is_new).count() as i32
        })?)
    }
}
/// The items of a constant array of integers; `None` for NULL and for a constant of another type.
pub fn integer_items(constant: PgRef<'_, sys::Const>) -> Result<Option<Vec<Option<i64>>>, SiftError> {
    array_items(constant, |kind| match kind {
        INT2OID => Some(|item| Ok(i64::from(item as i16))),
        INT4OID => Some(|item| Ok(i64::from(item as i32))),
        INT8OID => Some(|item| Ok(item as i64)),
        _ => None,
    })
}
/// The items of a constant array of texts; `None` for NULL and for a constant of another type.
pub fn text_items(constant: PgRef<'_, sys::Const>) -> Result<Option<Vec<Option<String>>>, SiftError> {
    array_items(constant, |kind| match kind {
        TEXTOID => Some(string_of),
        _ => None,
    })
}
type ReadItem<T> = fn(sys::Datum) -> Result<T, SiftError>;
fn array_items<T>(
    constant: PgRef<'_, sys::Const>,
    decoder: impl FnOnce(u32) -> Option<ReadItem<T>>,
) -> Result<Option<Vec<Option<T>>>, SiftError> {
    let Some(value) = constant.value() else { return Ok(None) };
    let kind = element_type(constant.consttype())?;
    if kind == 0 {
        return Ok(None);
    }
    let Some(read) = decoder(kind) else { return Ok(None) };
    // SAFETY: the nonzero element type identifies an array and selects its decoder.
    unsafe {
        let super::planner::ArrayValues { values: items, nulls, count, .. } = super::planner::array_values(value)?;
        let (values, is_null) = (opt_slice(items, count as usize), opt_slice(nulls, count as usize));
        let item = |(&item, &is_null): (&sys::Datum, &bool)| (!is_null).then(|| read(item)).transpose();
        let owned = values.iter().zip(is_null).map(item).collect::<Result<_, _>>()?;
        guard(|| {
            sys::pfree(items.cast());
            sys::pfree(nulls.cast());
        })?;
        Ok(Some(owned))
    }
}
