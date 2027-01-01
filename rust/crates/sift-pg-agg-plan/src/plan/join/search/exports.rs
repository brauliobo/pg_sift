use super::{HOST, JoinExtCtx, PgJoinHost};
use crate::plan::abi::join::CSiftAggJoinShape;
use crate::plan::abi::rewrite::CAggPlan;
use crate::plan::host::join as join_host;
use crate::plan::join::pg::{
    OID_DATE, OID_TIMESTAMP, SIFT_AGG_ARM_SINGLE, list_append, list_make_ptrs, p_u64, pg_call, pg_call_ret,
    pg_cost_gucs, pg_var_info, u64_p, u64_pm,
};
use crate::plan::join::search::ext::pairs;
use core::cell::RefCell;
use core::ffi::{CStr, c_int, c_void};
use core::ptr;
use sift_abi::PgNode;
use sift_col_api::agg_join::host::{JoinHost, RelSet};
use sift_col_api::agg_join::rels::{note_try_fact_call, test_try_fact_calls};
use sift_col_api::agg_join::{common, empty_reads, join_path, period, raise_order, raise_order_cut, seed, td_order};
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
    common::key_types_agree(&HOST, f, d, coll)
}
pub fn join_ec_equates(ec: PgRef<'_, EquivalenceClass>) -> Result<bool, SiftError> {
    common::ec_equates(&HOST, u64_p(ec.as_ptr()))
}
pub fn join_std_ec_ops(ec: PgRef<'_, EquivalenceClass>) -> Result<bool, SiftError> {
    common::std_ec_ops(&HOST, u64_p(ec.as_ptr()))
}
pub fn join_key_op(ri: PgRef<'_, sys::RestrictInfo>) -> Result<(Option<PgRef<'_, sys::Node>>, bool), SiftError> {
    let (op, null_safe) = common::join_key_op(&HOST, u64_p(ri.as_ptr()), true)?;
    // The operator belongs to the restriction clause.
    Ok((unsafe { PgRef::from_raw(crate::pg::u64_ptr(op)) }, null_safe))
}
pub fn join_dim_rel_readable(root: u64, rel: u64) -> Result<bool, SiftError> {
    let mut l = false;
    common::dim_rel_readable_lim(&HOST, root, rel, &mut l)
}
/// Whether the rows of `rel` are cut by a LIMIT.
pub(crate) fn join_dim_rel_limited(root: u64, rel: u64) -> Result<bool, SiftError> {
    let mut limited = false;
    common::dim_rel_readable_lim(&HOST, root, rel, &mut limited)?;
    Ok(limited)
}
pub fn join_dim_rel_ok(root: u64, rel: u64, nd: i32) -> Result<bool, SiftError> {
    common::dim_rel_ok(&HOST, root, rel, nd)
}
pub fn join_dim_rel_passes(root: u64, rel: u64, nd: i32, mode: u32, on_pairs: bool) -> Result<bool, SiftError> {
    common::dim_rel_passes(&HOST, root, rel, nd, mode, on_pairs)
}
pub fn child_resno(tlist: u64, v: u64) -> Result<i32, SiftError> {
    let (varno, varattno, _, _, _, _, _) = pg_var_info(p_u64(v))?;
    sift_col_api::agg_join::rels::child_resno(&HOST, tlist, varno, i32::from(varattno))
}
pub fn target_has(target: u64, v: u64) -> Result<bool, SiftError> {
    let exprs = join_host::pathtarget_exprs(p_u64(target))?;
    let (varno, varattno, _, _, _, _, _) = pg_var_info(p_u64(v))?;
    sift_col_api::agg_join::rels::target_has(&HOST, exprs, varno, i32::from(varattno))
}
pub fn batch_path_rows(path: u64) -> Result<f64, SiftError> {
    Ok(f64::from_bits((sift_col_api::agg_join::rels::batch_path_rows(&HOST, path)?).to_bits()))
}
pub fn join_collect_lateral(
    root: PgRef<'_, sys::Node>,
    base: PgSet<'_>,
    topk: bool,
) -> Result<(RelSet, RelSet), SiftError> {
    sift_col_api::agg_join::rels::collect_lateral(&HOST, u64_p(root.as_ptr()), u64_p(base.as_ptr()), topk)
}
pub fn join_fact_needs_elem(root: PgRef<'_, sys::Node>, lns: &RelSet, f: u32) -> Result<bool, SiftError> {
    sift_col_api::agg_join::rels::fact_needs_elem(&HOST, u64_p(root.as_ptr()), lns, f)
}
pub fn join_for_clauses(
    root: PgRef<'_, sys::Node>,
    base: PgSet<'_>,
    clause: &dyn Fn(u64) -> Result<bool, SiftError>,
) -> Result<bool, SiftError> {
    common::join_for_clauses(
        &PgJoinHost { ctx: JoinExtCtx::ForClause(clause) },
        u64_p(root.as_ptr()),
        u64_p(base.as_ptr()),
    )
}
pub fn join_in_target(rel: *mut PgNode, v: *mut PgNode) -> Result<bool, SiftError> {
    common::in_target(&HOST, u64_p(rel), u64_p(v))
}
pub fn join_pair_expr(p: *mut PgNode, e: *mut PgNode) -> Result<*mut PgNode, SiftError> {
    let (Some(pr), Some(er)) = (unsafe {
        (sift_pg_base::pg::borrow::PgRef::from_raw(p.cast()), sift_pg_base::pg::borrow::PgRef::from_raw(e.cast()))
    }) else {
        return Ok(ptr::null_mut());
    };
    pairs::pair_expr(pr, er).map(p_u64)
}
pub fn join_place_period(sh: u64, ri: u64) -> Result<bool, SiftError> {
    period::place_period(&HOST, sh, ri)
}
pub fn join_place_bound(root: u64, sh: u64, ri: u64) -> Result<bool, SiftError> {
    period::place_bound(&HOST, root, sh, ri)
}
pub fn join_make_periods_rs(
    root: u64,
    sh: u64,
    place: fn(u64, u64, u64) -> Result<bool, SiftError>,
    seen: u64,
) -> Result<bool, SiftError> {
    period::make_periods(&PgJoinHost { ctx: JoinExtCtx::PeriodPlaceRs { fn_ptr: place } }, root, sh, seen)
}
pub fn join_placeholder_in_quals(root: PgRef<'_, sys::Node>, base: PgSet<'_>) -> Result<bool, SiftError> {
    sift_col_api::agg_join::pairs::join_placeholder_in_quals(&HOST, u64_p(root.as_ptr()), u64_p(base.as_ptr()))
}
pub(crate) fn join_seed_resid(p: &mut CAggPlan, sh: &CSiftAggJoinShape) -> Result<bool, SiftError> {
    sift_col_api::agg_join::pairs::seed_resid(&HOST, u64_p(ptr::from_mut(p)), u64_p(p.root), u64_p(ptr::from_ref(sh)))
}
pub(crate) fn join_seed_dims(
    p: &mut CAggPlan,
    sh: &CSiftAggJoinShape,
    extra: Option<PgRef<'_, sys::Node>>,
    allow_tests: bool,
) -> Result<bool, SiftError> {
    seed::seed_dims(
        &HOST,
        u64_p(ptr::from_mut(p)),
        u64_p(p.root),
        u64_p(ptr::from_ref(sh)),
        extra.map_or(0, |e| u64_p(e.as_ptr())),
        allow_tests,
    )
}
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
fn refuse_eval_order(msg: &CStr) -> Result<(), SiftError> {
    crate::plan::pb::refuse::export_arm_refused_cat(
        crate::plan::join::search::ptr_cast(SIFT_AGG_ARM_SINGLE.as_ptr()),
        crate::plan::join::search::ptr_cast(msg.as_ptr()),
        crate::plan::consts::AGG_REFUSE_JOIN,
        crate::plan::join::pg::SAGG_RCAT_EVAL_ORDER,
    )?;
    Ok(())
}
pub(crate) fn join_refuse_unread_lookup() -> Result<(), SiftError> {
    refuse_eval_order(c"a lookup that may raise, which PostgreSQL may not run")
}
pub(crate) fn join_test_dims_reordered(sh: &CSiftAggJoinShape) -> Result<bool, SiftError> {
    let td_bad = sh.td_bad;
    if td_bad {
        refuse_eval_order(c"EXISTS test dimension error-order proof failed")?;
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
fn par_paths(o: u64) -> Result<u64, SiftError> {
    let gucs = pg_cost_gucs()?;
    if ((join_host::structs::relation(p_u64(o))?[0] >> 19) & 1) != 0 && gucs.max_parallel_workers_per_gather > 0 {
        Ok(join_host::structs::relation_paths(p_u64(o))?[1])
    } else {
        Ok(0)
    }
}

#[allow(clippy::too_many_arguments)]
fn empty_reads_call(
    root: u64,
    paths: u64,
    partial: u64,
    fact: u32,
    elem_rels: u64,
    for_probe: bool,
    key_raises: bool,
    want_none: bool,
) -> Result<(u32, u64), SiftError> {
    let fl = u64::from(for_probe) | (u64::from(key_raises) << 1) | (u64::from(want_none) << 2);
    let ov = {
        let (r, nr, pr) = empty_reads::empty_reads_of(
            &HOST,
            root,
            paths,
            partial,
            u64::from(fact) as u32,
            elem_rels,
            (fl & 1) != 0,
            ((fl >> 1) & 1) != 0,
            ((fl >> 2) & 1) != 0,
            ((fl >> 3) & 1) != 0,
        )?;
        [r as u64, nr, pr]
    };
    Ok((ov[0] as u32, ov[1]))
}
pub(crate) fn join_empty_reads_dims(root: u64, o: u64, fact: u32, elem_rels: u64) -> Result<(u32, u64), SiftError> {
    let own = empty_reads::own_paths(&HOST, root, o)?;
    let par = par_paths(o)?;
    empty_reads_call(root, own, par, fact, elem_rels, false, false, true)
}
pub(crate) fn join_empty_reads_paths_dims(
    root: u64,
    ps: u64,
    par: u64,
    fact: u32,
    elem_rels: u64,
) -> Result<(u32, u64), SiftError> {
    let par_l = if par != 0 { list_make_ptrs(&[par])? } else { ptr::null_mut::<c_void>().cast() };
    empty_reads_call(root, ps, u64_pm(par_l), fact, elem_rels, false, false, true)
}
pub(crate) fn join_probe_empty_reads(
    root: u64,
    o: u64,
    fact: u32,
    elem_rels: u64,
    key_raises: bool,
) -> Result<u32, SiftError> {
    let own = empty_reads::own_paths(&HOST, root, o)?;
    let par = par_paths(o)?;
    Ok(empty_reads_call(root, own, par, fact, elem_rels, true, key_raises, false)?.0)
}
pub(crate) fn join_first_quals(root: u64, fact: u64) -> Result<u64, SiftError> {
    let bri = p_u64::<u8>(join_host::structs::relation(p_u64(fact))?[2]);
    let ord = crate::plan::unnest::plan::quals_in_order_inner(p_u64(root), bri.cast())?.cast::<u8>();
    let mut quals = 0u64;
    for ri in unsafe { sift_pg_base::pg::ast::list_iter_ptr::<c_void>(ord.cast()) } {
        quals = list_append(quals, join_host::structs::restriction(ri.cast(), 0)?[0])?;
    }
    join_host::fix_ops(p_u64(quals))?;
    Ok(quals)
}
pub extern "C" fn sift_agg_ec_equates(ec: *const EquivalenceClass) -> bool {
    pg_call_ret(false, || join_ec_equates(unsafe { sift_pg_base::pg::planner::live(ec)? }))
}
pub(crate) fn join_rels_have_index(
    root: *mut sift_abi::PgNode,
    relids: *mut sift_abi::PgNode,
) -> Result<bool, SiftError> {
    sift_col_api::agg_join::rels::rels_have_index(&HOST, u64_pm(root), u64_pm(relids))
}
pub extern "C" fn sift_agg_rels_have_index(
    root: *mut sift_abi::HostPlannerInfo,
    relids: *mut sift_abi::PgBitmapset,
) -> bool {
    pg_call_ret(false, || sift_col_api::agg_join::rels::rels_have_index(&HOST, u64_pm(root), u64_pm(relids)))
}
pub fn sift_query_touches_sift(root: *mut sift_abi::HostPlannerInfo) -> bool {
    pg_call_ret(false, || {
        let ep = pg_cost_gucs()?.planner_epoch;
        let r = root.cast::<c_void>();
        if ep != 0 {
            let hit = TOUCH_MEMO.with(|m| {
                let b = m.borrow();
                b.0.iter().find(|e| e.epoch == ep && e.root == r.cast()).map(|e| e.val)
            });
            if let Some(v) = hit {
                return Ok(v);
            }
        }
        let v = sift_col_api::agg_join::rels::query_touches_sift(&HOST, u64_pm(r))?;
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
fn plan_join(
    plan: fn(&PgJoinHost<'static>, u64, u64, u64, u64, i32, u64) -> Result<(), SiftError>,
    root: u64,
    [joined, outer, inner]: [u64; 3],
    jointype: c_int,
    extra: u64,
) {
    pg_call(|| {
        let kind = join_host::join_type(jointype as u64)? as i32;
        plan(&HOST, root, joined, outer, inner, kind, extra)
    });
}
pub fn sift_agg_materialize_inner(
    root: *mut sift_abi::HostPlannerInfo,
    joinrel: *mut sift_abi::HostRelOptInfo,
    outerrel: *mut sift_abi::HostRelOptInfo,
    innerrel: *mut sift_abi::HostRelOptInfo,
    jointype: c_int,
    extra: *mut sift_pg_sys::pg::JoinPathExtraData,
) {
    let relations = [u64_pm(joinrel), u64_pm(outerrel), u64_pm(innerrel)];
    plan_join(join_path::materialize_inner, u64_pm(root), relations, jointype, u64_pm(extra));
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
            let jt = join_host::integer_value(jt_node.cast())? as i64 as c_int;
            let rl = sift_pg_base::sys::pg_list_nth_ptr::<c_void>(list.cast(), 6).unwrap_or(ptr::null_mut());
            *jointype = jt;
            *restrictlist = rl;
        }
        Ok(true)
    })
}
pub fn sift_agg_join_paths(
    root: *mut sift_abi::HostPlannerInfo,
    joinrel: *mut sift_abi::HostRelOptInfo,
    outerrel: *mut sift_abi::HostRelOptInfo,
    innerrel: *mut sift_abi::HostRelOptInfo,
    jointype: c_int,
    extra: *mut sift_pg_sys::pg::JoinPathExtraData,
) {
    let relations = [u64_pm(joinrel), u64_pm(outerrel), u64_pm(innerrel)];
    plan_join(join_path::join_paths, u64_pm(root), relations, jointype, u64_pm(extra));
}
pub(crate) fn placeholder_is_expr(r: *mut sift_abi::PgNode, v: *mut sift_abi::PgNode) -> Result<bool, SiftError> {
    sift_col_api::agg_join::pairs::placeholder_is_expr(&HOST, u64_pm(r), u64_pm(v))
}
pub(crate) fn join_has_custom_path(
    p: sift_pg_base::pg::borrow::PgRef<'_, sift_pg_sys::pg::Node>,
) -> Result<bool, SiftError> {
    sift_col_api::agg_join::pairs::has_custom_path(&HOST, u64_pm(p.as_ptr()), false)
}
pub(crate) fn join_path_raises(
    root: PgRef<'_, sys::PlannerInfo>,
    inner: Option<PgRef<'_, sys::Path>>,
    quals: PgListRef<'_, sys::RestrictInfo>,
) -> Result<bool, SiftError> {
    sift_col_api::agg_join::pairs::path_raises(
        &HOST,
        u64_p(root.as_ptr()),
        inner.map_or(0, |p| u64_p(p.as_ptr())),
        u64_p(quals.as_ptr()),
    )
}
pub(crate) fn join_whole_input_block(
    root: PgRef<'_, sys::PlannerInfo>,
    path: PgRef<'_, sys::Path>,
    nb: bool,
) -> Result<bool, SiftError> {
    sift_col_api::agg_join::pairs::whole_input_block(&HOST, u64_p(root.as_ptr()), u64_p(path.as_ptr()), nb)
}
pub(crate) fn join_subquery_blocking(
    root: PgRef<'_, sys::PlannerInfo>,
    path: PgRef<'_, sys::Path>,
) -> Result<bool, SiftError> {
    sift_col_api::agg_join::pairs::subquery_blocking(&HOST, u64_p(root.as_ptr()), u64_p(path.as_ptr()))
}
pub(crate) fn join_own_paths<'a>(
    root: PgRef<'a, sys::PlannerInfo>,
    out: PgRef<'a, sys::RelOptInfo>,
) -> Result<(PgListRef<'a, sys::Path>, bool), SiftError> {
    let r = u64_p(root.as_ptr());
    let paths = empty_reads::own_paths(&HOST, r, u64_p(out.as_ptr()))?;
    let block = sift_col_api::agg_join::pairs::need_block(&HOST, r)?;
    // The host builds the list in the current planner context.
    Ok((unsafe { PgListRef::from_raw(p_u64(paths)) }, block))
}
pub(crate) fn agg_spec_ext(p: &crate::plan::abi::rewrite::CAggPlan) -> Result<*mut sift_abi::PgNode, SiftError> {
    let p_raw = ptr::from_ref(p).cast_mut().cast();
    let root = join_host::structs::tail::aggregate_plan(p_raw)?[0];
    Ok(p_u64(seed::spec_ext(&HOST, u64_p(p_raw), root)?))
}
