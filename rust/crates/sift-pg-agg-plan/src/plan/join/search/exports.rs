use super::HOST;
pub(crate) use super::ext::pairs::pair_expr as join_pair_expr;
pub(crate) use super::relations::indexed as join_rels_have_index;
use crate::plan::abi::join::CSiftAggJoinShape;
use crate::plan::abi::rewrite::CAggPlan;
use crate::plan::host::join as join_host;
use crate::plan::host::pg::RelationPaths;
use crate::plan::join::pg::{OID_DATE, OID_TIMESTAMP, pg_call, pg_call_ret, pg_cost_gucs, u64_p};
use core::cell::RefCell;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_col_api::agg_join::host::JoinHost;
use sift_col_api::agg_join::rels::{note_try_fact_call, test_try_fact_calls};
use sift_col_api::agg_join::{common, raise_order, raise_order_cut, td_order};
use sift_host::SiftError;
use sift_pg_base::pg::borrow::{PgListRef, PgRef, PgSet};
use sift_pg_sys::pg as sys;
use sift_pg_sys::pg::EquivalenceClass;
#[derive(Copy, Clone, Default)]
struct TouchMemo {
    epoch: u64,
    root: *mut u8,
    val: bool,
}
sift_pg_base::pg_backend_local! {
    static TOUCH_MEMO: RefCell<([TouchMemo; 8], usize)> =
        const { RefCell::new(([TouchMemo { epoch: 0, root: ptr::null_mut(), val: false }; 8], 0)) };
}
#[inline]
pub const fn date_ts_pair(a: u32, b: u32) -> bool {
    (a == OID_DATE && b == OID_TIMESTAMP) || (a == OID_TIMESTAMP && b == OID_DATE)
}
pub fn join_key_types_agree(f: u32, d: u32, coll: u32) -> Result<bool, SiftError> {
    use common::KeyComparison::*;
    match common::key_comparison(f, d) {
        Compatible => Ok(true),
        Incompatible => Ok(false),
        Text => Ok(coll != 0 && crate::plan::bridge::ast_helpers::coll_det(coll)?),
        Image => super::pg::image_key_type(f),
    }
}
pub fn join_ec_equates(ec: PgRef<'_, EquivalenceClass>) -> bool {
    common::ec_equates(ec.ec_members().of::<sys::EquivalenceMember>().map(|m| m.em_is_child()))
}
pub fn join_std_ec_ops(ec: PgRef<'_, EquivalenceClass>) -> bool {
    common::std_ec_ops(
        ec.ec_opfamilies().iter(),
        ec.ec_sources().iter().map(|source| {
            let clause = source?.cast::<sys::RestrictInfo>()?.clause()?;
            let (kind, op) = clause.operator()?;
            (kind == sift_pg_base::pg::nodes::OperatorKind::Call).then(|| op.opno())
        }),
    )
}
pub fn join_key_op(ri: PgRef<'_, sys::RestrictInfo>) -> Result<(Option<PgRef<'_, sys::Node>>, bool), SiftError> {
    use sift_pg_base::pg::{exprs, nodes::OperatorKind};
    let Some(clause) = ri.clause() else { return Ok((None, false)) };
    let (op, null_safe) = if let Some((OperatorKind::Call, op)) = clause.operator() {
        (op, false)
    } else if let Some(negation) = clause.cast::<sys::BoolExpr>()
        && negation.boolop() == sys::BoolExprType::NOT_EXPR
        && let Some((OperatorKind::Distinct, op)) = negation.args().get(0).and_then(|n| n.operator())
    {
        (op, true)
    } else {
        return Ok((None, false));
    };
    if op.args().len() != 2 || op.opno() >= sift_abi::pg::FIRST_NORMAL_OID {
        return Ok((None, null_safe));
    }
    let left = exprs::type_of(op.args().get(0))?;
    let flags = join_host::complex::join_support(op.opno().into(), left.into())?.0;
    let usable = flags & 1 != 0 || (flags & 2 != 0 && date_ts_pair(left, exprs::type_of(op.args().get(1))?));
    Ok((usable.then(|| op.node()), null_safe))
}
pub(crate) use super::dense::in_target as join_in_target;
pub(crate) use super::dimensions::{Dimension, join_dim_rel_ok};
pub(crate) use super::placeholder::{join_placeholder_in_quals, placeholder_is_expr};
pub(crate) use super::relations::{batch_path_rows, child_resno, child_targets, target_has};
pub(crate) use super::residual::join_seed_resid;
pub(crate) use super::seed_dims::join_seed_dims;
pub fn join_prep_test_dim(
    root: PgRef<'_, sys::Node>,
    upper: PgRef<'_, sys::Node>,
    out_rel: PgRef<'_, sys::Node>,
    sh: &mut CSiftAggJoinShape,
) -> Result<(bool, bool), SiftError> {
    td_order::prep_test_dim(
        &HOST,
        u64_p(root.as_ptr()),
        u64_p(upper.as_ptr()),
        u64_p(out_rel.as_ptr()),
        u64_p(ptr::from_mut(sh)),
    )
}
fn refuse_eval_order(msg: &str) -> Result<(), SiftError> {
    crate::plan::pb::refuse::single_refused(
        crate::plan::consts::AGG_REFUSE_JOIN,
        crate::plan::join::pg::SAGG_RCAT_EVAL_ORDER,
        msg,
    )
}
pub(crate) fn join_refuse_unread_lookup() -> Result<(), SiftError> {
    refuse_eval_order("a lookup that may raise, which PostgreSQL may not run")
}
pub(crate) fn join_test_dims_reordered(sh: &CSiftAggJoinShape) -> Result<bool, SiftError> {
    let td_bad = sh.td_bad;
    if td_bad {
        refuse_eval_order("EXISTS test dimension error-order proof failed")?;
    }
    Ok(td_bad)
}
pub fn join_cut_rels(root: u64, out_rel: u64) -> Result<u64, SiftError> {
    let set = raise_order_cut::join_cut_rels(&HOST, root, out_rel)?;
    HOST.bms_build(&set)
}
pub(crate) fn join_raise_order_ok(p: &mut CAggPlan, sh: &CSiftAggJoinShape, cut: PgSet<'_>) -> Result<bool, SiftError> {
    raise_order::raise_order_ok(
        &HOST,
        u64_p(ptr::from_mut(p)),
        u64_p(p.root),
        u64_p(p.out),
        u64_p(ptr::from_ref(sh)),
        u64_p(cut.as_ptr()),
    )
}
pub(crate) fn join_rows_quiet(p: &mut CAggPlan, sh: &CSiftAggJoinShape) -> Result<bool, SiftError> {
    raise_order::rows_quiet(&HOST, u64_p(ptr::from_mut(p)), u64_p(p.root), u64_p(ptr::from_ref(sh)))
}
pub(crate) fn join_first_quals<'a>(
    root: PgRef<'_, sys::PlannerInfo>,
    fact: PgRef<'a, sys::RelOptInfo>,
) -> Result<PgListRef<'a, sys::Node>, SiftError> {
    let clauses: Vec<_> = crate::plan::unnest::plan::quals_in_order_inner(Some(root), fact.baserestrictinfo())?
        .map(|(_, clause)| clause)
        .collect();
    let quals = sift_pg_base::pg::exprs::list_of(&clauses)?;
    crate::plan::host::pg::ast_fix_ops(quals.as_ptr().cast())?;
    Ok(quals)
}
pub extern "C" fn sift_agg_ec_equates(ec: *const EquivalenceClass) -> bool {
    pg_call_ret(false, || Ok(join_ec_equates(unsafe { sift_pg_base::pg::planner::live(ec)? })))
}
pub fn sift_agg_rels_have_index(root: PgRef<'_, sys::PlannerInfo>, relids: PgSet<'_>) -> bool {
    pg_call_ret(false, || super::relations::indexed(root, relids))
}
pub fn sift_query_touches_sift(root: PgRef<'_, sys::PlannerInfo>) -> bool {
    pg_call_ret(false, || {
        let ep = pg_cost_gucs()?.planner_epoch;
        let r = root.as_ptr();
        if ep != 0 {
            let hit = TOUCH_MEMO.with(|m| {
                let b = m.borrow();
                b.0.iter().find(|e| e.epoch == ep && e.root == r.cast()).map(|e| e.val)
            });
            if let Some(v) = hit {
                return Ok(v);
            }
        }
        let v = super::relations::touches(root)?;
        if ep != 0 {
            TOUCH_MEMO.with(|m| {
                let mut b = m.borrow_mut();
                let idx = b.1;
                b.0[idx] = TouchMemo { epoch: ep, root: r.cast(), val: v };
                b.1 = (idx + 1) & 7;
            });
        }
        Ok(v)
    })
}
pub extern "C" fn sift_agg_join_test_try_fact_calls(reset: bool) -> i64 {
    test_try_fact_calls(reset)
}
pub fn note_try_fact() {
    note_try_fact_call();
}
fn plan_join<'a>(
    plan: fn(&super::paths::JoinSearch<'a>) -> Result<(), SiftError>,
    root: PgRef<'a, sys::PlannerInfo>,
    [joined, outer, inner]: [PgRef<'a, sys::RelOptInfo>; 3],
    jointype: c_int,
    extra: Option<PgRef<'a, sys::JoinPathExtraData>>,
) {
    pg_call(|| {
        let kind = crate::plan::host::pg::join_type(jointype as u64)? as i32;
        let extra = extra.ok_or_else(|| SiftError::invariant("missing join path data"))?;
        plan(&super::paths::JoinSearch { root, joined, outer, inner, kind, extra })
    });
}
pub fn sift_agg_materialize_inner(
    root: PgRef<'_, sys::PlannerInfo>,
    joinrel: PgRef<'_, sys::RelOptInfo>,
    outerrel: PgRef<'_, sys::RelOptInfo>,
    innerrel: PgRef<'_, sys::RelOptInfo>,
    jointype: c_int,
    extra: Option<PgRef<'_, sys::JoinPathExtraData>>,
) {
    plan_join(super::paths::JoinSearch::materialize, root, [joinrel, outerrel, innerrel], jointype, extra);
}
pub unsafe extern "C" fn sift_agg_join_path_info(
    cp: *const c_void,
    jointype: *mut c_int,
    restrictlist: *mut *mut c_void,
) -> bool {
    pg_call_ret(false, || {
        let (mask, path) = join_host::ext::tail::custom_path(unsafe { sift_pg_base::pg::planner::live(cp)? })?;
        if mask & 4 == 0 || path.custom_paths().is_empty() {
            return Ok(false);
        }
        let Some(list) = path.custom_private().and_then(|n| n.list()) else { return Ok(false) };
        if list.len() < 7 {
            return Ok(false);
        }
        let list = list.as_ptr();
        unsafe {
            let jt_node = sift_pg_base::sys::pg_list_nth_ptr::<c_void>(list.cast(), 5).unwrap_or(ptr::null_mut());
            let jt = crate::plan::host::inspect::integer_value(jt_node.cast()) as i64 as c_int;
            let rl = sift_pg_base::sys::pg_list_nth_ptr::<c_void>(list.cast(), 6).unwrap_or(ptr::null_mut());
            *jointype = jt;
            *restrictlist = rl;
        }
        Ok(true)
    })
}
pub fn sift_agg_join_paths(
    root: PgRef<'_, sys::PlannerInfo>,
    joinrel: PgRef<'_, sys::RelOptInfo>,
    outerrel: PgRef<'_, sys::RelOptInfo>,
    innerrel: PgRef<'_, sys::RelOptInfo>,
    jointype: c_int,
    extra: Option<PgRef<'_, sys::JoinPathExtraData>>,
) {
    plan_join(super::paths::JoinSearch::paths, root, [joinrel, outerrel, innerrel], jointype, extra);
}
pub(crate) fn join_has_custom_path(p: PgRef<'_, sift_pg_sys::pg::Node>) -> Result<bool, SiftError> {
    super::errors::has_custom_path(p.cast(), false)
}
pub(crate) use super::errors::{
    path_raises as join_path_raises, subquery_blocking as join_subquery_blocking,
    whole_input_block as join_whole_input_block,
};
pub(crate) fn join_own_paths<'a>(
    root: PgRef<'a, sys::PlannerInfo>,
    out: &'a RelationPaths<'_>,
) -> Result<(PgListRef<'a, sys::Node>, bool), SiftError> {
    Ok((super::choices::list(root, out, super::choices::Purpose::Reads)?, super::errors::need_block(root)?))
}
