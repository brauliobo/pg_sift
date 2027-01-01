//! Summaries of the lists of records in a document, one row of the relation for each record.

use super::two_level;
use crate::plan::abi::scope::{
    CScopeListCubeFilter, SCOPE_LAYOUT_LC_STR, SCOPE_MAX_LC_COLS_C, SCOPE_MAX_LC_FILTERS_C, ScopePlan, plain_agg_col,
};
use crate::plan::consts::{OID_INT8, OID_TEXT};
use crate::plan::scope::columns::column_path;
use crate::plan::scope::lookup_map::document::{document_rel, is_isolated};
use crate::plan::scope::matching::pairs::joined_pairs;
use crate::plan::scope::periods::cover::outer_join;
use crate::plan::scope::pg::cat::tail::unfiltered_aggregate_kind;
use crate::plan::scope::pg_leaf::{TryAuxCtx, init_aux_scope_plan};
use crate::plan::scope::plan_driver::compile_summary;
use crate::plan::scope::plan_path::emit::add_path_parts;
use crate::plan::scope::plan_path::{fact_ok, index_col};
use core::slice;
use sift_abi::agg::{SAGG_AVG, SAGG_COUNT, SAGG_COUNT_STAR, SAGG_MAX, SAGG_MIN, SAGG_SUM};
use sift_abi::ffi::CSiftColDef;
use sift_f2_agg::scope::exec::{SLC_FLT_EQ, SLC_FLT_IS_NOT_NULL, SLC_FLT_IS_NULL, SLC_FLT_NE};
use sift_host::SiftError;
use sift_pg_agg_abi::acc::CSiftAggCall;
use sift_pg_base::pg::borrow::PgRef;
use sift_pg_base::pg::exprs;
use sift_pg_base::pg::nodes::OperatorKind;
use sift_pg_sys::Node;
use sift_pg_sys::pg::{
    Aggref, Const, FLOAT4OID, FLOAT8OID, INT2OID, INT4OID, INT8OID, NullTest, NullTestType, RelOptInfo, RestrictInfo,
    String as PgString, TEXTOID, TargetEntry, Var,
};
use sift_vec::scope_plan::cube_dim_engine::{lc_assign_group_slot, lc_find_or_add_out_col, lc_path_matches_col};

use sift_host::pg_consts_shared::{F_TEXTEQ, F_TEXTNE};
/// The first argument number of an aggregate that stands for a text column of the records.
const TEXT_ARGUMENT: i32 = 100;

type Expr<'a> = PgRef<'a, Node>;

/// The position of a column in the lists that `expr` reads, by the columns that `places` has.
fn list_column(plan: &ScopePlan<'_>, places: &[i8], expr: Option<Expr<'_>>) -> Option<i32> {
    let column = expr.and_then(exprs::unrelabeled)?.cast::<Var>()?;
    let known = column.varno() as u32 == plan.lc_rel?.relid() && column.varlevelsup() == 0;
    let at = usize::try_from(column.varattno()).ok()?.checked_sub(1)?;
    let place = *places.get(..plan.lc_ncols as usize)?.get(at)?;
    (known && place >= 0).then_some(i32::from(place))
}
/// The text column of the lists that `expr` reads.
pub(super) fn text_column(plan: &ScopePlan<'_>, expr: Option<Expr<'_>>) -> Option<i32> {
    list_column(plan, &plan.lc_col_str, expr)
}
/// The number column of the lists that `expr` reads.
pub(super) fn number_column(plan: &ScopePlan<'_>, expr: Option<Expr<'_>>) -> Option<i32> {
    list_column(plan, &plan.lc_col_val, expr)
}

/// The position in `leaves` of the column `name` of the lists at `path`, or -1.
fn list_leaf(columns: &[CSiftColDef], leaves: &[u16], path: &str, name: &[u8]) -> i8 {
    let holds = |leaf: &u16| {
        columns.get(usize::from(*leaf)).is_some_and(|column| {
            !column.path.is_null() && lc_path_matches_col(column_path(column).as_bytes(), path.as_bytes(), name)
        })
    };
    leaves.iter().position(holds).map_or(-1, |at| at as i8)
}

/// Finds the lists of the summary that the relation reads, and binds its columns to them.
pub(super) fn bind_lists(plan: &mut ScopePlan<'_>, mapped: bool, with_facts: bool) -> Result<Option<i32>, SiftError> {
    let Some(rel) = plan.lc_rel.filter(|_| plan.layout.nlist_cubes > 0) else { return Ok(None) };
    let Some(records) = document_rel(plan.root, rel, mapped, true)? else { return Ok(None) };
    let attno = index_col(plan, records.document.column.as_ptr().cast())?;
    let columns = plan.columns()?;
    let Some(path) = (attno > 0).then(|| records.document.stored_path(columns, attno, "[]")).flatten() else {
        return Ok(None);
    };
    let complete = if mapped { 3 } else { 1 };
    let cubes = &plan.layout.list_cubes[..usize::from(plan.layout.nlist_cubes)];
    let found = cubes.iter().position(|cube| {
        cube.complete & 3 == complete
            && (!with_facts || cube.complete & 4 != 0)
            && columns
                .get(usize::from(cube.parent_leaf))
                .is_some_and(|parent| !parent.path.is_null() && column_path(parent) == path)
    });
    let (names, types) = (records.function.funccolnames(), records.function.funccoltypes());
    let Some(found) = found.filter(|_| names.len() <= SCOPE_MAX_LC_COLS_C) else { return Ok(None) };
    let cube = cubes[found];
    plan.lc_ncols = names.len() as i32;
    plan.lc_col_str.fill(-1);
    plan.lc_col_val.fill(-1);
    for (at, name) in names.indexed::<PgString>() {
        let Some(kind) = types.get(at) else { return Ok(None) };
        let name = name.sval().map_or(&[][..], |name| name.to_bytes());
        match kind {
            TEXTOID => plan.lc_col_str[at] = list_leaf(columns, &cube.str_leaf[..usize::from(cube.nstr)], &path, name),
            FLOAT8OID | FLOAT4OID | INT2OID | INT4OID | INT8OID => {
                plan.lc_col_val[at] = list_leaf(columns, &cube.val_leaf[..usize::from(cube.nval)], &path, name);
            }
            _ => {}
        }
    }
    Ok(Some(found as i32))
}

/// The number of the added filter; `None` when the plan has no place for it.
pub(super) fn add_filter(plan: &mut ScopePlan<'_>, filter: CScopeListCubeFilter) -> Option<i32> {
    let at = plan.spec.lc_nfilters;
    *plan.spec.lc_filters.get_mut(usize::from(at))? = filter;
    plan.spec.lc_nfilters += 1;
    Some(i32::from(at))
}

/// The filter on a text column that `predicate` is, added to the plan.
pub(super) fn add_predicate(
    plan: &mut ScopePlan<'_>,
    predicate: Option<Expr<'_>>,
    is_where: bool,
) -> Result<Option<i32>, SiftError> {
    let Some(predicate) = predicate.and_then(exprs::unrelabeled) else { return Ok(None) };
    let is_where = u8::from(is_where);
    if let Some(test) = predicate.cast::<NullTest>().filter(|test| !test.argisrow()) {
        let op = if test.nulltesttype() == NullTestType::IS_NULL { SLC_FLT_IS_NULL } else { SLC_FLT_IS_NOT_NULL };
        let column = text_column(plan, test.arg());
        return Ok(column.and_then(|column| {
            add_filter(plan, CScopeListCubeFilter { str_idx: column as u8, op, is_where, val_idx: -1 })
        }));
    }
    let Some((column, op, value)) = text_comparison(plan, predicate)? else { return Ok(None) };
    if usize::from(plan.spec.lc_nfilters) >= SCOPE_MAX_LC_FILTERS_C {
        return Ok(None);
    }
    let Some(value) = exprs::text_node(value)? else { return Ok(None) };
    let values = plan.spec.lc_filter_vals;
    let val_idx = crate::plan::host::client::list_length(values) as i16;
    plan.spec.lc_filter_vals = crate::plan::host::pg::append(values.cast(), value.as_ptr().cast())?.cast();
    Ok(add_filter(plan, CScopeListCubeFilter { str_idx: column as u8, op, is_where, val_idx }))
}

/// A text column compared with a constant: the column, the comparison and the constant.
fn text_comparison<'a>(
    plan: &ScopePlan<'_>,
    predicate: Expr<'a>,
) -> Result<Option<(i32, u8, PgRef<'a, Const>)>, SiftError> {
    let Some((OperatorKind::Call, call)) = predicate.operator() else { return Ok(None) };
    let args = call.args();
    if args.len() != 2 || !exprs::is_deterministic(call.inputcollid())? {
        return Ok(None);
    }
    let op = match exprs::function_of(call.opno(), call.opfuncid())? {
        F_TEXTEQ => SLC_FLT_EQ,
        F_TEXTNE => SLC_FLT_NE,
        _ => return Ok(None),
    };
    let sides = [(args.get(0), args.get(1)), (args.get(1), args.get(0))];
    Ok(sides.into_iter().find_map(|(column, value)| {
        Some((text_column(plan, column)?, op, value.and_then(exprs::unrelabeled)?.cast::<Const>()?))
    }))
}

pub fn try_list_cube(tc: &TryAuxCtx<'_>) -> Result<bool, SiftError> {
    Ok(try_direct(tc)? || two_level::try_two_level_list_cube(tc)?)
}

fn try_direct(tc: &TryAuxCtx<'_>) -> Result<bool, SiftError> {
    let (root, rels) = (tc.query.root(), tc.relations());
    let folded = usize::from(tc.semi.folded != 0);
    if rels.iter().count() != 3 || root.join_info_list().len() > 1 + folded {
        return Ok(false);
    }
    let mut lists = None;
    for rel in rels.iter().filter_map(|rti| root.rel(rti)) {
        if document_rel(root, rel, false, true)?.is_some() && lists.replace(rel).is_some() {
            return Ok(false);
        }
    }
    let Some(lists) = lists else { return Ok(false) };
    if !is_isolated(root, lists, rels)? {
        return Ok(false);
    }
    let mut others = rels.iter().filter(|&rti| rti != lists.relid());
    let (Some(a), Some(b)) = (others.next(), others.next()) else { return Ok(false) };
    Ok(try_pair(tc, lists, a, b)? || try_pair(tc, lists, b, a)?)
}

fn try_pair<'p>(tc: &TryAuxCtx<'p>, lists: PgRef<'p, RelOptInfo>, fact: u32, pairs: u32) -> Result<bool, SiftError> {
    let root = tc.query.root().as_ptr().cast();
    let outer = outer_join(root)?;
    let Some(mut plan) = init_aux_scope_plan(tc, fact as i32, pairs as i32, outer) else { return Ok(false) };
    plan.lc_rel = Some(lists);
    let added = !outer
        && lists.lateral_relids().contains(fact)
        && fact_ok(root, plan.fact.as_ptr().cast())?
        && plan.pairs.is_some_and(|pairs| pairs.joininfo().is_empty())
        && joined_pairs(&mut plan)?
        && compile_summary(&mut plan, tc.extra, tc.out)?;
    if added {
        add_path_parts(slice::from_mut(&mut *plan), tc.input_rel.as_ptr().cast(), tc.out, tc.extra)?;
    }
    Ok(added)
}

pub fn list_cube_prepare(plan: &mut ScopePlan<'_>) -> Result<bool, SiftError> {
    let Some(found) = bind_lists(plan, false, false)? else { return Ok(false) };
    let Some(rel) = plan.lc_rel else { return Ok(false) };
    for clause in rel.baserestrictinfo().of::<RestrictInfo>() {
        if clause.pseudoconstant() || add_predicate(plan, clause.clause(), true)?.is_none() {
            return Ok(false);
        }
    }
    plan.spec.list_cube = true;
    plan.spec.lc_group_idx = found as u8;
    Ok(true)
}

pub fn list_cube_group(plan: &mut ScopePlan<'_>, expr: Option<Expr<'_>>) -> Option<i32> {
    let column = text_column(plan, expr).filter(|_| plan.spec.list_cube)?;
    let groups = &mut plan.spec.lc_group_str[..SCOPE_LAYOUT_LC_STR];
    lc_assign_group_slot(groups, &mut plan.spec.lc_ngroup_strs, column as u8)
}

/// The group that gives `expr`; a column that a filter holds to one value becomes a group.
pub fn list_cube_out_col(plan: &mut ScopePlan<'_>, expr: Option<Expr<'_>>) -> Option<i32> {
    let column = text_column(plan, expr).filter(|_| plan.spec.list_cube)?;
    let filters = &plan.spec.lc_filters[..usize::from(plan.spec.lc_nfilters)];
    let filters = filters.iter().map(|filter| (filter.str_idx, filter.op, filter.is_where)).collect::<Vec<_>>();
    let groups = &mut plan.spec.lc_group_str[..SCOPE_LAYOUT_LC_STR];
    let slot = lc_find_or_add_out_col(groups, &mut plan.spec.lc_ngroup_strs, &filters, column as u8);
    (slot >= 0).then_some(slot)
}

/// The kind of an aggregate of one argument, without its filter.
pub(super) fn aggregate_of(call: PgRef<'_, Aggref>) -> Result<Option<(u32, Option<Expr<'_>>)>, SiftError> {
    let (is_known, kind) = unfiltered_aggregate_kind(crate::pg::opt_abi(Some(call)))?;
    let argument = call.args().get(0).and_then(PgRef::cast::<TargetEntry>);
    Ok(argument.filter(|_| is_known != 0 && call.args().len() == 1).map(|entry| (kind as u32, entry.expr())))
}

pub fn list_cube_agg(
    plan: &mut ScopePlan<'_>,
    written: PgRef<'_, Aggref>,
    call: PgRef<'_, Aggref>,
) -> Result<Option<CSiftAggCall>, SiftError> {
    if !call.aggdistinct().is_empty() || !call.aggorder().is_empty() {
        return Ok(None);
    }
    let mut fclause = 0;
    if call.aggfilter().is_some() {
        let Some(filter) = add_predicate(plan, call.aggfilter(), false)? else { return Ok(None) };
        fclause = 1 + filter;
    }
    let argument = if call.aggstar() {
        Some((SAGG_COUNT_STAR, -1, OID_INT8))
    } else {
        match aggregate_of(call)? {
            Some((kind @ (SAGG_COUNT | SAGG_SUM | SAGG_AVG | SAGG_MIN | SAGG_MAX), argument)) => {
                match text_column(plan, argument).filter(|_| kind == SAGG_COUNT) {
                    Some(column) => Some((kind, TEXT_ARGUMENT + column, OID_TEXT)),
                    None => match number_column(plan, argument) {
                        Some(column) => Some((kind, column, exprs::type_of(argument)?)),
                        None => None,
                    },
                }
            }
            _ => None,
        }
    };
    Ok(argument.map(|(kind, attno, typid)| {
        let mut call: CSiftAggCall = sift_pg_base::zero::FromZeros::new_zeroed();
        call.kind = kind;
        call.arg = plain_agg_col(attno, typid, 0);
        call.restype = written.aggtype();
        call.fclause = fclause;
        call
    }))
}

/// Whether the rest of the plan reads nothing that the lists do not have.
pub fn list_cube_finalize(plan: &ScopePlan<'_>) -> bool {
    let spec = &plan.spec;
    !spec.list_cube
        || !spec.has_dim_usage
            && !spec.by_member
            && !plan.has_distinct_agg
            && spec.nlookups == 0
            && spec.nbin_bands == 0
            && spec.nperiods == 0
            && spec.nkey_rel_groups == 0
            && !spec.month_shifted
            && !spec.map_each
}
