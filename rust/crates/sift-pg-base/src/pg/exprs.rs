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
pub fn type_of(expr: Option<Expr<'_>>) -> Result<u32, SiftError> {
    let Some(node) = expr else { return Ok(0) };
    let known = match node.tag() {
        NodeTag::T_Var => node.cast::<sys::Var>().map(PgRef::<sys::Var>::vartype),
        NodeTag::T_Const => node.cast::<sys::Const>().map(PgRef::<sys::Const>::consttype),
        NodeTag::T_Param => node.cast::<sys::Param>().map(PgRef::<sys::Param>::paramtype),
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
        // SAFETY: the expression is live.
        None => Ok(guard(|| unsafe { sys::exprType(raw(node).cast()) })?),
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

/// # Safety
/// `value` must be a value of type text.
unsafe fn string_of(value: sys::Datum) -> Result<String, SiftError> {
    // SAFETY: a text value is a varlena.
    let packed = guard(|| unsafe { super::server::pg_detoast_datum_packed(value as *mut _) })?;
    let mut len = 0;
    // SAFETY: the call gives the bytes of the packed value, which lives in the current memory context.
    let bytes = unsafe {
        let start = externs::sift_f2e_pg_varlena_bytes(packed.cast(), &raw mut len);
        opt_slice(start.cast::<u8>(), len as usize)
    };
    Ok(String::from_utf8_lossy(bytes).into_owned())
}
fn text_value(constant: PgRef<'_, sys::Const>) -> Option<sys::Datum> {
    constant.value().filter(|_| constant.consttype() == TEXTOID)
}
/// The value of a constant of type text that is not NULL.
pub fn text(constant: PgRef<'_, sys::Const>) -> Result<Option<String>, SiftError> {
    // SAFETY: the constant is of this type.
    text_value(constant).map(|value| unsafe { string_of(value) }).transpose()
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
pub fn value_type(expr: Expr<'_>) -> Result<ValueType, SiftError> {
    let node = raw(expr);
    // SAFETY: the expression is live.
    Ok(guard(|| unsafe {
        ValueType { typid: sys::exprType(node), typmod: sys::exprTypmod(node), collation: sys::exprCollation(node) }
    })?)
}
/// Whether equal strings of the collation have equal bytes; true for no collation.
pub fn is_deterministic(collation: u32) -> Result<bool, SiftError> {
    // SAFETY: the catalog lookup takes any OID.
    Ok(collation == 0 || guard(|| unsafe { sys::get_collation_isdeterministic(collation) })?)
}
/// Whether the node itself gives and compares strings only with deterministic collations.
pub fn is_deterministic_node(expr: Expr<'_>) -> Result<bool, SiftError> {
    if matches!(expr.tag(), NodeTag::T_List | NodeTag::T_TargetEntry | NodeTag::T_CaseWhen) {
        return Ok(true);
    }
    let node = raw(expr);
    // SAFETY: the expression is live.
    let (result, input) = guard(|| unsafe { (sys::exprCollation(node), sys::exprInputCollation(node)) })?;
    Ok(is_deterministic(result)? && is_deterministic(input)?)
}
pub fn returns_set(expr: Expr<'_>) -> Result<bool, SiftError> {
    // SAFETY: the expression is live.
    Ok(guard(|| unsafe { sys::expression_returns_set(raw(expr)) })?)
}
/// The operator with its sides exchanged; 0 for none.
pub fn commutator(operator: u32) -> Result<u32, SiftError> {
    // SAFETY: the catalog lookup takes any OID.
    Ok(guard(|| unsafe { sys::get_commutator(operator) })?)
}
/// 0 for a type that is no array.
pub fn element_type(array: u32) -> Result<u32, SiftError> {
    // SAFETY: the catalog lookup takes any OID.
    Ok(guard(|| unsafe { sys::get_element_type(array) })?)
}
/// 0 for a type without arrays.
pub fn array_type(element: u32) -> Result<u32, SiftError> {
    // SAFETY: the catalog lookup takes any OID.
    Ok(guard(|| unsafe { sys::get_array_type(element) })?)
}
pub fn is_array(typid: u32) -> Result<bool, SiftError> {
    Ok(element_type(typid)? != 0)
}
/// A column of the row that a scan gives to its expressions.
pub fn scan_column<'a>(column: i16, value: ValueType) -> Result<Expr<'a>, SiftError> {
    let ValueType { typid, typmod, collation } = value;
    // SAFETY: the new node lives in the current memory context.
    unsafe { live(guard(|| sys::makeVar(sys::INDEX_VAR, column, typid, typmod, collation, 0))?) }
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
    let items = list_of(items)?;
    // SAFETY: the list is live.
    unsafe { live(guard(|| sys::make_andclause(raw_list(items)))?).map(Some) }
}
pub fn copy(expr: Expr<'_>) -> Result<Expr<'_>, SiftError> {
    // SAFETY: the expression is live; its copy points to nothing of it.
    unsafe { live(guard(|| sys::copyObjectImpl(raw(expr).cast()))?) }
}
/// A copy of an expression over the first range table entry that reads the entry `target` instead.
pub fn copied_to_entry(expr: Expr<'_>, target: u32) -> Result<Expr<'_>, SiftError> {
    let copied = copy(expr)?;
    // SAFETY: the copy is live, and nothing else reads it yet.
    guard(|| unsafe { sys::ChangeVarNodes(raw(copied).cast(), 1, target as c_int, 0) })?;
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
pub fn call<'a>(
    function: u32,
    result: u32,
    args: List<'a>,
    collation: u32,
    input_collation: u32,
) -> Result<PgRef<'a, sys::FuncExpr>, SiftError> {
    let format = sys::CoercionForm::COERCE_EXPLICIT_CALL;
    // SAFETY: the arguments are live.
    unsafe { live(guard(|| sys::makeFuncExpr(function, result, raw_list(args), collation, input_collation, format))?) }
}
/// The expression with every part computed that needs no row and no parameter.
pub fn folded(expr: Expr<'_>) -> Result<Expr<'_>, SiftError> {
    // SAFETY: the expression is live.
    unsafe { live(guard(|| sys::eval_const_expressions(ptr::null_mut(), raw(expr).cast()))?) }
}

/// Whether a function of the expression may give a value for a NULL argument.
pub fn calls_nonstrict(expr: Option<Expr<'_>>) -> Result<bool, SiftError> {
    // SAFETY: the expression is live, or null.
    Ok(guard(|| unsafe { sys::contain_nonstrict_functions(raw_node(expr)) })?)
}
/// The function of an operator call; the planner sets it only in the expressions it has seen.
pub fn function_of(operator: u32, known: u32) -> Result<u32, SiftError> {
    // SAFETY: the catalog lookup takes any OID.
    if known != 0 { Ok(known) } else { Ok(guard(|| unsafe { sys::get_opcode(operator) })?) }
}
/// # Safety
/// `list` must be a new list of OIDs that nothing else reads.
unsafe fn oids(list: *mut sys::List) -> Result<Vec<u32>, SiftError> {
    // SAFETY: the caller hands over the list.
    unsafe {
        let oids = PgOidList::from_raw(list.cast()).iter().collect();
        guard(|| sys::list_free(list))?;
        Ok(oids)
    }
}
/// The operator families in which a merge join can use the operator.
pub fn merge_families(operator: u32) -> Result<Vec<u32>, SiftError> {
    // SAFETY: the catalog lookup takes any OID and gives a new list.
    unsafe { oids(guard(|| sys::get_mergejoin_opfamilies(operator))?) }
}
/// The relation and every relation below it, which stay locked for reads; none when it has no child.
pub fn relation_tree(relid: u32) -> Result<Vec<u32>, SiftError> {
    let lock = sys::AccessShareLock as c_int;
    // SAFETY: the catalog lookups take any OID and give a new list.
    unsafe {
        oids(guard(|| {
            if sys::has_subclass(relid) {
                sys::find_all_inheritors(relid, lock, ptr::null_mut())
            } else {
                ptr::null_mut()
            }
        })?)
    }
}
/// Whether the user may read every relation of the query.
pub fn may_read(query: PgRef<'_, sys::Query>) -> Result<bool, SiftError> {
    let (entries, permissions) = (query.rtable(), query.rteperminfos());
    // SAFETY: both lists are live parts of one query.
    Ok(guard(|| unsafe { sys::ExecCheckPermissions(raw_list(entries), raw_list(permissions), false) })?)
}
pub fn check_stack() -> Result<(), SiftError> {
    // SAFETY: the check reads only the settings of this backend.
    Ok(guard(|| unsafe { sys::check_stack_depth() })?)
}
pub fn in_parallel_mode() -> Result<bool, SiftError> {
    // SAFETY: the call reads only the state of this backend.
    Ok(guard(|| unsafe { sys::IsInParallelMode() })?)
}

/// Whether two expressions are the same but for their place in the text of the query.
pub fn equal(a: Option<Expr<'_>>, b: Option<Expr<'_>>) -> Result<bool, SiftError> {
    // SAFETY: the expressions are live, or null.
    Ok(guard(|| unsafe { sys::equal(raw_node(a).cast(), raw_node(b).cast()) })?)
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
    // SAFETY: the value is an array of this type; the call gives two new arrays with an item for each of the value.
    Ok(guard(|| unsafe {
        let (mut items, mut nulls, mut count) = (ptr::null_mut(), ptr::null_mut(), 0);
        let (mut len, mut by_value, mut align) = (0, false, 0);
        sys::get_typlenbyvalalign(kind, &raw mut len, &raw mut by_value, &raw mut align);
        let array = sys::pg_detoast_datum(value as *mut _).cast();
        sys::deconstruct_array(
            array,
            kind,
            c_int::from(len),
            by_value,
            align,
            &raw mut items,
            &raw mut nulls,
            &raw mut count,
        );
        let (items, nulls) = (opt_slice(items, count as usize), opt_slice(nulls, count as usize));
        let same = |a: usize, b: usize| sys::datumIsEqual(items[a], items[b], by_value, c_int::from(len));
        let is_new = |&at: &usize| !nulls[at] && !(0..at).any(|before| !nulls[before] && same(at, before));
        (0..items.len()).filter(is_new).count() as i32
    })?)
}
/// The items of a constant array of integers; `None` for NULL and for a constant of another type.
pub fn integer_items(constant: PgRef<'_, sys::Const>) -> Result<Option<Vec<Option<i64>>>, SiftError> {
    let Some(value) = constant.value() else { return Ok(None) };
    // SAFETY: the catalog lookup takes any OID.
    let kind = guard(|| unsafe { sys::get_element_type(constant.consttype()) })?;
    let read: fn(sys::Datum) -> i64 = match kind {
        INT2OID => |item| i64::from(item as i16),
        INT4OID => |item| i64::from(item as i32),
        INT8OID => |item| item as i64,
        _ => return Ok(None),
    };
    // SAFETY: the value is an array of this type.
    unsafe { array_items(value, kind, |item| Ok(read(item))).map(Some) }
}
/// The items of a constant array of texts; `None` for NULL and for a constant of another type.
pub fn text_items(constant: PgRef<'_, sys::Const>) -> Result<Option<Vec<Option<String>>>, SiftError> {
    let Some(value) = constant.value().filter(|_| constant.consttype() == sys::TEXTARRAYOID) else { return Ok(None) };
    // SAFETY: the value is an array of texts, and so is each of its items.
    unsafe { array_items(value, TEXTOID, |item| string_of(item)).map(Some) }
}
/// # Safety
/// `value` must be an array with items of the built-in type `kind`.
unsafe fn array_items<T>(
    value: sys::Datum,
    kind: u32,
    read: impl Fn(sys::Datum) -> Result<T, SiftError>,
) -> Result<Vec<Option<T>>, SiftError> {
    let (mut items, mut nulls, mut count) = (ptr::null_mut(), ptr::null_mut(), 0);
    // SAFETY: the caller gives the type; the call gives two new arrays with an item for each of the value.
    unsafe {
        guard(|| {
            let array = sys::pg_detoast_datum(value as *mut _).cast();
            sys::deconstruct_array_builtin(array, kind, &raw mut items, &raw mut nulls, &raw mut count);
        })?;
        let (values, is_null) = (opt_slice(items, count as usize), opt_slice(nulls, count as usize));
        let item = |(&item, &is_null): (&sys::Datum, &bool)| (!is_null).then(|| read(item)).transpose();
        let owned = values.iter().zip(is_null).map(item).collect::<Result<_, _>>()?;
        guard(|| {
            sys::pfree(items.cast());
            sys::pfree(nulls.cast());
        })?;
        Ok(owned)
    }
}
