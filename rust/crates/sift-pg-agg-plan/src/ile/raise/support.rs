//! Whether PostgreSQL may call a function of the user to compare values.

use super::{Found, Item, Query, RaiseWalk};
use crate::abi::consts::{BTEQUAL_STRATEGY, BTORDER_PROC, INT4ARRAYOID, INT8ARRAYOID, TEXTARRAYOID, TIDOID};
use crate::ile::key_rels::Expr;
use crate::ile::{leaf, native};
use crate::plan::consts::{
    F_FLOAT8_FLOAT4_OID as F_FLOAT8_FLOAT4, F_INT4_INT2_OID as F_INT4_INT2, F_INT8_INT2_OID as F_INT8_INT2,
    F_INT8_INT4_OID as F_INT8_INT4, F_INT8_NUMERIC,
};
use crate::plan::node::RECORDOID;
use sift_abi::pg::{
    BOOLOID, BPCHAROID, BYTEAOID, CHAROID, DATEOID, ENUM_TYPE_CODE, FIRST_NORMAL_OID, FLOAT4OID, FLOAT8OID, INT2OID,
    INT4OID, INT8OID, INTERVALOID, JSONBOID, JSONOID, NAMEOID, NUMERICOID, OIDOID, TEXTOID, TIMEOID, TIMESTAMPOID,
    TIMESTAMPTZOID, TIMETZOID, UUIDOID, VARCHAROID,
};
use sift_host::SiftError;
use sift_pg_base::pg::borrow::PgRefOpt as _;
use sift_pg_base::pg::borrow::{PgListRef, PgRef};
use sift_pg_base::pg::exprs;
use sift_pg_base::pg::tree::any_child;
use sift_pg_core::sys::crt::host_cb as native_ast;
use sift_pg_sys::Node;
use sift_pg_sys::pg::{self as sys, F_INT4_NUMERIC, NodeTag};

const INT2ARRAYOID: u32 = 1005;
const FLOAT8ARRAYOID: u32 = 1022;
const COMPOSITE: u64 = b'c' as u64;
const MAX_TYPE_DEPTH: i32 = 8;
const F_INT2_NUMERIC: u32 = 1783;
/// The operators that match a regular expression; the last four ignore case.
const MATCHES: [&str; 8] = [
    "textregexeq",
    "textregexne",
    "nameregexeq",
    "nameregexne",
    "texticregexeq",
    "texticregexne",
    "nameicregexeq",
    "nameicregexne",
];

type List<'a> = PgListRef<'a, Node>;

fn is_of_user(function: u64) -> bool {
    function >= u64::from(FIRST_NORMAL_OID)
}
fn function_of(operator: u64) -> Result<u32, SiftError> {
    exprs::function_of(operator as u32, 0)
}
fn is_user_operator(operator: u64) -> Found {
    Ok(is_of_user(operator) || (operator != 0 && is_of_user(function_of(operator)?.into())))
}
pub(in crate::ile) fn is_user_range(kind: u32) -> Found {
    if kind < FIRST_NORMAL_OID {
        return Ok(false);
    }
    let base = leaf::base_type(kind)?;
    Ok(is_of_user(base) && (native::type_info_bool(3, base)? || native::type_info_bool(4, base)?))
}
fn has_own_comparison(kind: u32) -> Found {
    let [_, _, compare, hash, hash_extended, equal, less, greater] = native::type_cache_raw(u64::from(kind))?;
    Ok([compare, hash, hash_extended].into_iter().any(is_of_user)
        || is_user_operator(equal)?
        || is_user_operator(less)?
        || is_user_operator(greater)?)
}
/// Whether comparing two values of the type may call a function of the user.
pub(in crate::ile) fn is_user_compared(kind: u32) -> Found {
    is_user_compared_in(kind, 0)
}
fn is_user_compared_in(kind: u32, depth: i32) -> Found {
    if depth > MAX_TYPE_DEPTH {
        return Ok(true);
    }
    if matches!(
        kind,
        BOOLOID
            | INT2OID
            | INT4OID
            | INT8OID
            | FLOAT4OID
            | FLOAT8OID
            | NUMERICOID
            | TEXTOID
            | VARCHAROID
            | BPCHAROID
            | NAMEOID
            | CHAROID
            | BYTEAOID
            | DATEOID
            | TIMEOID
            | TIMETZOID
            | TIMESTAMPOID
            | TIMESTAMPTZOID
            | INTERVALOID
            | UUIDOID
            | JSONOID
            | JSONBOID
            | OIDOID
            | TIDOID
            | INT2ARRAYOID
            | INT4ARRAYOID
            | INT8ARRAYOID
            | TEXTARRAYOID
            | FLOAT8ARRAYOID
    ) {
        return Ok(false);
    }
    let base = leaf::base_type(kind)? as u32;
    if base == RECORDOID {
        return Ok(true);
    }
    let element = native_ast::element_type(kind)? as u32;
    if element != 0 {
        return is_user_compared_in(element, depth + 1);
    }
    let of_multirange = native::type_info_bool(4, u64::from(base))?;
    let base = if of_multirange { leaf::multirange_range(base)? as u32 } else { base };
    let class = leaf::type_kind(base)?;
    if class != COMPOSITE {
        return Ok(base >= FIRST_NORMAL_OID
            && (native::type_info_bool(3, u64::from(base))? || (depth > 0 && class != ENUM_TYPE_CODE)));
    }
    if has_own_comparison(base)? {
        return Ok(true);
    }
    let mut columns = [0u32; 256];
    let count = leaf::attributes(base, columns.as_mut_ptr().cast(), columns.len() as u64)? as usize;
    for &column in columns.iter().take(count) {
        if is_user_compared_in(column, depth + 1)? {
            return Ok(true);
        }
    }
    Ok(false)
}
pub(super) fn compares_user_type(exprs: List<'_>) -> Found {
    for expr in exprs.iter() {
        if is_user_compared(exprs::type_of(expr)?)? {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Whether the values are matched with a constant pattern that is valid and cheap.
pub(super) fn is_constant_match(function: &str, args: List<'_>, collation: u32) -> Found {
    let Some(kind) = MATCHES.iter().position(|&name| name == function).filter(|_| args.len() == 2 && collation != 0)
    else {
        return Ok(false);
    };
    let pattern = args.get(1);
    let Some(text) = pattern.and_then(PgRef::cast::<sys::Const>).filter(|text| text.consttype() == TEXTOID) else {
        return Ok(false);
    };
    Ok(native_ast::deterministic(collation)? != 0
        && (text.constisnull()
            || native::regex_bool(
                pattern.as_ptr().cast::<sift_abi::PgNode>(),
                u64::from(kind >= 4),
                u64::from(collation),
            )?))
}

/// Whether the planner has yet to compute the call, which then may raise. A cast that widens a constant never does.
pub(super) fn is_unplanned_constant(function: u32, args: List<'_>) -> Found {
    fn is_computed(node: Item<'_>) -> Found {
        Ok(matches!(
            node.tag(),
            NodeTag::T_Var
                | NodeTag::T_Param
                | NodeTag::T_Aggref
                | NodeTag::T_WindowFunc
                | NodeTag::T_SubLink
                | NodeTag::T_SubPlan
                | NodeTag::T_GroupingFunc
                | NodeTag::T_PlaceHolderVar
                | NodeTag::T_CaseTestExpr
        ) || any_child(node, is_computed)?)
    }
    let widens = matches!(
        function,
        F_INT8_INT4 | F_INT8_INT2 | F_INT4_INT2 | F_INT2_NUMERIC | F_INT4_NUMERIC | F_INT8_NUMERIC | F_FLOAT8_FLOAT4
    ) && args.len() == 1
        && args.of::<sys::Const>().next().is_some();
    Ok(!widens && !args.node().map_or(Ok(false), is_computed)?)
}

pub(super) fn order_function(family: u32, left: u64, right: u64) -> Result<u32, SiftError> {
    Ok(leaf::family_proc(u64::from(family), left, right, BTORDER_PROC)? as u32)
}
/// Whether a merge or hash join of columns of these types may call a function of the user.
pub(in crate::ile) fn joins_by_user(family: u32, left: u32, right: u32) -> Found {
    let (group, left, right) = (u64::from(family), u64::from(left), u64::from(right));
    if !native::populated_bool(1, group, 0)? {
        return Ok(false);
    }
    let equal = native::opfamily_member(group, left, right, BTEQUAL_STRATEGY)?;
    if equal != 0 {
        let hashes = native::operators_raw(0, equal, 0, 0, 0)?;
        if is_of_user(function_of(equal)?.into()) || (hashes[0] != 0 && hashes[1..3].iter().any(|&f| is_of_user(f))) {
            return Ok(true);
        }
    }
    Ok(order_function(family, left, right)? >= FIRST_NORMAL_OID)
}

/// Whether PostgreSQL may derive equalities that raise from two or more equalities of the query.
pub(in crate::ile) fn derives_raising(query: Query<'_>) -> Found {
    fn add<'a>(node: Expr<'a>, found: &mut Vec<PgRef<'a, sys::OpExpr>>) -> Result<(), SiftError> {
        let mut items = Vec::new();
        exprs::conjuncts(node, &mut items);
        for item in items {
            if let Some(from) = item.cast::<sys::FromExpr>() {
                add(from.fromlist().node(), found)?;
                add(from.quals(), found)?;
            } else if let Some(join) = item.cast::<sys::JoinExpr>() {
                add(join.larg(), found)?;
                add(join.rarg(), found)?;
                add(join.quals(), found)?;
            } else if let Some(call) = item.cast::<sys::OpExpr>().filter(|call| call.args().len() == 2)
                && native_ast::mergeable(call.opno(), exprs::type_of(call.args().get(0))?)? != 0
            {
                found.push(call);
            }
        }
        Ok(())
    }
    let mut equalities = Vec::new();
    add(query.jointree().map(PgRef::node), &mut equalities)?;
    if equalities.len() < 2 {
        return Ok(false);
    }
    let mut raising = 0;
    for equality in equalities {
        let families = exprs::merge_families(equality.opno())?;
        let mut is_user = !families.is_empty() && compares_user_type(equality.args())?;
        for family in families {
            is_user = is_user || native::catalog_check_bool(3, u64::from(family))?;
        }
        raising += u32::from(is_user);
    }
    Ok(raising >= 2)
}

impl<'a> RaiseWalk<'a> {
    fn hash_raises(&mut self, operator: u32, [left, right]: [Item<'a>; 2], collation: u32) -> Found {
        let hashes = native::operators_raw(0, u64::from(operator), 0, 0, 0)?;
        Ok(hashes[0] != 0
            && (self.support_raises(hashes[1] as u32, exprs::list_of(&[left])?, INT4OID, collation)?
                || self.support_raises(hashes[2] as u32, exprs::list_of(&[right])?, INT4OID, collation)?))
    }

    /// Whether looking up a value in the hash table of a subquery may raise.
    pub(super) fn hashed_test_raises(&mut self, test: Expr<'a>) -> Found {
        let mut tests = Vec::new();
        exprs::conjuncts(test, &mut tests);
        for call in tests.into_iter().filter_map(PgRef::cast::<sys::OpExpr>) {
            let Some([left, right]) = pair(call) else { continue };
            let equal = native::operators_raw(1, u64::from(call.opno()), 0, 0, 0)?;
            if native::operators_raw(0, u64::from(call.opno()), 0, 0, 0)?[0] == 0 || equal[0] == 0 {
                continue;
            }
            let (function, collation) = (function_of(equal[1])?, call.inputcollid());
            if self.hash_raises(call.opno(), [left, right], collation)?
                || self.support_raises(function, exprs::list_of(&[right, right])?, BOOLOID, collation)?
            {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// Whether a hash or merge join by an operator of the user may raise.
    pub(super) fn operator_support_raises(&mut self, call: PgRef<'a, sys::OpExpr>) -> Found {
        let Some([left, right]) = pair(call).filter(|_| call.opno() >= FIRST_NORMAL_OID) else { return Ok(false) };
        let collation = call.inputcollid();
        if self.hash_raises(call.opno(), [left, right], collation)? {
            return Ok(true);
        }
        let types = native::operators_raw(2, u64::from(call.opno()), 0, 0, 0)?;
        let sides = [(left, types[0]), (right, types[1])];
        for family in exprs::merge_families(call.opno())? {
            if !native::populated_bool(1, u64::from(family), 0)? {
                continue;
            }
            for (a, b) in [(0, 1), (0, 0), (1, 1)] {
                let ((a, a_type), (b, b_type)) = (sides[a], sides[b]);
                let compare = order_function(family, a_type, b_type)?;
                if self.support_raises(compare, exprs::list_of(&[a, b])?, INT4OID, collation)? {
                    return Ok(true);
                }
            }
        }
        Ok(false)
    }
}
fn pair<'a>(call: PgRef<'a, sys::OpExpr>) -> Option<[Item<'a>; 2]> {
    let args = call.args();
    if args.len() == 2 { Some([args.get(0)?, args.get(1)?]) } else { None }
}
