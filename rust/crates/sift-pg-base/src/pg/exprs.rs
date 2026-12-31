//! Safe calls of PostgreSQL on borrowed expressions. A new node lives in the current memory context.

use super::borrow::{PgListRef, PgOidList, PgRef};
use super::planner::{live, raw, raw_list, raw_node};
use super::{externs, guard};
use core::ffi::c_int;
use core::ptr;
use sift_abi::pg::{BOOLOID, INT2OID, INT4OID, INT8OID, TEXTOID};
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

/// The value of a constant of type text that is not NULL.
pub fn text(constant: PgRef<'_, sys::Const>) -> Result<Option<String>, SiftError> {
    let Some(value) = constant.value().filter(|_| constant.consttype() == TEXTOID) else { return Ok(None) };
    // SAFETY: the value of a text constant is a varlena.
    let packed = guard(|| unsafe { super::server::pg_detoast_datum_packed(value as *mut _) })?;
    let mut len = 0;
    // SAFETY: the call gives the bytes of the packed value, which lives in the current memory context.
    let bytes = unsafe {
        let start = externs::sift_f2e_pg_varlena_bytes(packed.cast(), &raw mut len);
        crate::guard::opt_slice(start.cast::<u8>(), len as usize)
    };
    Ok(Some(String::from_utf8_lossy(bytes).into_owned()))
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
