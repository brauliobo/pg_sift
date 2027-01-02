use crate::ile::safety::{query_has_rls_root_impl, rel_security_ok_impl};
use crate::pg::{PlanRelOpt, PlanRootOpt, planner_node, required_node};
use crate::plan::cost::model::{
    SiftCardEst, SiftCardPred, SiftCardStatsView, SiftColCardStats, SiftCostInputs, SiftRsPbCostParams,
    SiftSampleGranule, Workers, evaluate_cost, sift_rs_agg_cold_share, sift_rs_card_estimate, sift_rs_card_sample_kept,
};
use crate::plan::host::inlines::stored_relation;
use crate::plan::host::pg;
use crate::plan::ir::shape_refuse::{SiftRsFilterReg, sift_rs_freg_add, sift_rs_freg_create};
use crate::plan::pb::backend::query;
use crate::plan::pb::card::CardQueryBuf;
use crate::plan::pb::gsets::reads_other_score_rs;
use crate::plan::pb::{Expr, backend, pg_expr_walk, pg_lappend_ref, pg_list_make3, sys_ref};
use core::cell::RefCell;
use core::ffi::{CStr, c_char, c_int, c_void};
use core::ptr;
use sift_abi::PgNode;
use sift_abi::handles::SiftScopeSpecs;
use sift_cost::card_stats::CARD_MAX_PREDS;
use sift_host::SiftError;
use sift_pg_agg_abi::agg::{CSiftAggExt, CSiftAggSpec};
use sift_pg_base::pg::borrow::{PgListRef, PgRef, PgRefOpt, PgSet};
use sift_pg_base::pg::gateway::pstrdup_checked;
use sift_pg_base::pg::{McxtOps, McxtRef, build::PgListBuf, exprs};
use sift_pg_col::scope_options::checked_scope;
use sift_pg_sys::pg as sys;
use sift_pg_sys::pg::{Node, NodeTag};
const SCP_SCOPE_IN: c_int = 8;
use crate::abi::consts::SIFT_SCOPE_MAX;
use crate::plan::consts::RELKIND_PARTITIONED_TABLE;
pub(crate) type CardStatsView<'a> = PgRef<'a, SiftCardStatsView>;
pub(crate) type AggSpecRef<'a> = PgRef<'a, CSiftAggSpec>;
pub(crate) trait CardStatsExt<'a>: Sized {
    fn get(self) -> &'a SiftCardStatsView;
    fn col(self, leaf: i32) -> Option<&'a SiftColCardStats>;
    fn sample(self) -> &'a [SiftSampleGranule];
    fn leaf_stats(self, leaf: i32) -> Result<Option<&'a SiftColCardStats>, SiftError>;
}
impl<'a> CardStatsExt<'a> for CardStatsView<'a> {
    #[inline]
    fn get(self) -> &'a SiftCardStatsView {
        // SAFETY: `CardStatsView` is constructed from a valid `SiftCardStatsView` for `'a`.
        unsafe { &*self.as_ptr() }
    }
    #[inline]
    fn col(self, leaf: i32) -> Option<&'a SiftColCardStats> {
        let sv = self.get();
        (leaf >= 0 && (leaf as u32) < sv.ncols && !sv.cols.is_null()).then(|| unsafe { &*sv.cols.add(leaf as usize) })
    }
    #[inline]
    fn sample(self) -> &'a [SiftSampleGranule] {
        let sv = self.get();
        unsafe { crate::guard::opt_slice(sv.sample, sv.n_sample as usize) }
    }
    #[inline]
    fn leaf_stats(self, leaf: i32) -> Result<Option<&'a SiftColCardStats>, SiftError> {
        let col =
            crate::plan::host::inlines::sift_card_col(unsafe { PgRef::from_raw(self.as_ptr().cast()) }, leaf as u64)?
                .as_ptr()
                .cast::<PgNode>();
        Ok(unsafe { col.cast::<SiftColCardStats>().as_ref() })
    }
}
pub(crate) trait AggSpecExt<'a> {
    fn get(self) -> &'a CSiftAggSpec;
    fn ext(self) -> Option<&'a CSiftAggExt>;
}
impl<'a> AggSpecExt<'a> for AggSpecRef<'a> {
    #[inline]
    fn get(self) -> &'a CSiftAggSpec {
        // SAFETY: `AggSpecRef` is constructed from a valid `CSiftAggSpec` for `'a`.
        unsafe { &*self.as_ptr() }
    }
    #[inline]
    fn ext(self) -> Option<&'a CSiftAggExt> {
        // SAFETY: `AggSpecRef` guarantees `ext` is null or readable for `'a`.
        unsafe { self.get().ext.as_ref() }
    }
}
pub fn snapshot_cost_params() -> SiftRsPbCostParams {
    query::guc_snapshot()
}
pub extern "C" fn sift_agg_cold_share(pages: f64) -> f64 {
    let p = snapshot_cost_params();
    sift_rs_agg_cold_share(pages, &p)
}
pub unsafe extern "C" fn sift_agg_estimate_cost(
    in_ptr: *const SiftCostInputs,
    selectivity: f64,
    is_preagg: bool,
    is_streaming: bool,
    fixed_cost: f64,
    n_workers: c_int,
    startup_out: *mut f64,
    total_out: *mut f64,
) {
    let p = snapshot_cost_params();
    unsafe {
        evaluate_cost(
            Workers::Fixed(n_workers),
            in_ptr.as_ref(),
            &p,
            selectivity,
            is_preagg,
            is_streaming,
            fixed_cost,
            (startup_out.as_mut(), total_out.as_mut()),
        );
    }
}
pub unsafe extern "C" fn sift_agg_choose_workers(
    in_ptr: *const SiftCostInputs,
    selectivity: f64,
    is_preagg: bool,
    is_streaming: bool,
    fixed_cost: f64,
    max_workers: c_int,
    startup_out: *mut f64,
    total_out: *mut f64,
) -> c_int {
    let p = snapshot_cost_params();
    unsafe {
        evaluate_cost(
            Workers::ChooseUpTo(max_workers),
            in_ptr.as_ref(),
            &p,
            selectivity,
            is_preagg,
            is_streaming,
            fixed_cost,
            (startup_out.as_mut(), total_out.as_mut()),
        )
    }
}
pub(crate) fn card_ensure_query_cols(
    sv: CardStatsView<'_>,
    preds: &[SiftCardPred],
    payload_cols: &[u16],
    lead_col: i32,
) -> Result<(), SiftError> {
    let raw = sv.get();
    if raw.ensure_col.is_none() {
        return Ok(());
    }
    let ncols = raw.ncols;
    let call_ensure = |col: u32| {
        backend::run::path_properties::card_ensure_col(
            unsafe { PgRef::from_raw(sv.as_ptr() as *mut PgNode) },
            col as u64,
        )
    };
    for pred in &preds[..preds.len().min(CARD_MAX_PREDS)] {
        if pred.kind != SCP_SCOPE_IN && (pred.col as u32) < ncols {
            call_ensure(pred.col as u32)?;
        }
    }
    for &col_u16 in payload_cols {
        let col = u32::from(col_u16);
        if col < ncols {
            call_ensure(col)?;
        }
    }
    if lead_col >= 0 && (lead_col as u32) < ncols {
        call_ensure(lead_col as u32)?;
    }
    Ok(())
}
fn card_query_with<R>(
    sv: CardStatsView<'_>,
    cq: &mut CardQueryBuf<'_>,
    f: impl FnOnce(&SiftCardStatsView, &crate::plan::cost::model::SiftCardQuery) -> R,
) -> Result<R, SiftError> {
    card_ensure_query_cols(sv, &cq.preds[..cq.npreds], &[], -1)?;
    let q = cq.as_query();
    // SAFETY: `sv` is valid and `q` points into `cq`.
    Ok(f(unsafe { &*sv.as_ptr() }, &q))
}
pub(super) fn card_estimate_buf(sv: CardStatsView<'_>, cq: &mut CardQueryBuf<'_>) -> Result<SiftCardEst, SiftError> {
    card_query_with(sv, cq, |stats, q| {
        let mut out = SiftCardEst {
            total_live_rows: 0.0,
            est_rows: 0.0,
            selectivity: 0.0,
            g_eff: 0.0,
            g_total: 0.0,
            b_pred_comp: 0.0,
            b_pay_dec: 0.0,
            key_correlation: 0.0,
            confidence: 0.0,
            exact_zero: false,
            used_scope_l2: false,
            decided: [0.0; CARD_MAX_PREDS],
            shared: [false; CARD_MAX_PREDS],
            has_uncovered_quals: false,
        };
        // SAFETY: `stats` and `q` are valid and `out` is a valid mutable stack value.
        unsafe { sift_rs_card_estimate(stats, q, &mut out) };
        out
    })
}
pub(super) fn card_sample_kept_buf(
    sv: CardStatsView<'_>,
    cq: &mut CardQueryBuf<'_>,
    kept: &mut [bool],
) -> Result<(), SiftError> {
    card_query_with(sv, cq, |stats, q| {
        // SAFETY: `stats` and `q` are valid and `kept` has `sv.n_sample()` entries.
        unsafe { sift_rs_card_sample_kept(stats, q, kept) };
    })
}
pub(crate) fn freg_create_rs(cx: McxtRef<'_>) -> Result<&mut SiftRsFilterReg, SiftError> {
    cx.hold(sift_rs_freg_create(query::pivot_filters() as u32))
}
pub unsafe extern "C" fn sift_freg_add(r: *mut SiftRsFilterReg, canon: *const c_void, len: u32) -> c_int {
    unsafe { sift_rs_freg_add(r.as_mut(), crate::guard::opt_slice(canon.cast(), len as usize)) }
}
pub fn plan_query_ok_rs(root: PlanRootOpt<'_>, output_rel: PlanRelOpt<'_>) -> Result<bool, SiftError> {
    let g = query::guc_flags();
    let enable_agg = (g.flags & (1 << 0)) != 0;
    let without_sift_agg = (g.flags & (1 << 1)) != 0;
    if !enable_agg || without_sift_agg {
        return Ok(false);
    }
    let Some(parse) = sys_ref(root).and_then(|planner| planner.parse()) else {
        return Ok(false);
    };
    if parse.has_distinct_on() || parse.has_target_srfs() {
        return Ok(false);
    }
    if !parse.has_aggs() && parse.group_clause().is_empty() && parse.distinct_clause().is_empty() {
        return Ok(false);
    }
    if sys_ref(output_rel).and_then(|rel| rel.reltarget()).is_none() {
        return Ok(false);
    }
    let tlist = parse.target_list().as_ptr().cast();
    let triple = pg_list_make3(tlist, parse.having_qual().as_ptr().cast(), parse.jointree().as_ptr().cast())?;
    // SAFETY: the list is new, and lives with the parts of the query it holds.
    let triple = unsafe { PgRef::from_raw(triple) };
    Ok(backend::sift_range::nulled_placeholder(triple, root)? == 0)
}
pub fn plan_fact_ok_rs(root: PlanRootOpt<'_>, rel: PlanRelOpt<'_>) -> Result<bool, SiftError> {
    let Some((planner, fact)) = sys_ref(root).zip(sys_ref(rel)) else {
        return Ok(false);
    };
    if fact.reloptkind() != sys::RelOptKind::RELOPT_BASEREL || !fact.lateral_relids().is_empty() {
        return Ok(false);
    }
    if query_has_rls_root_impl(planner_node(&root.as_ptr().cast()))?
        || !rel_security_ok_impl(required_node(&root.as_ptr().cast())?, planner_node(&rel.as_ptr().cast()))?
        || reads_other_score_rs(sys_ref(root), fact.relid())?
    {
        return Ok(false);
    }
    let Some(entry) = planner.rte(fact.relid()).filter(|entry| !entry.inh() && entry.tablesample().is_none()) else {
        return Ok(false);
    };
    Ok(stored_entry(entry) && crate::ile::keys_src::rel_has_source_impl(planner, fact)?)
}
fn stored_entry(entry: PgRef<'_, sys::RangeTblEntry>) -> bool {
    stored_relation(u64::from(entry.rtekind().0), u64::from(entry.relkind() as u8))
}
/// The base relations below `rel`, as a new set.
pub fn plan_base_relids_rs<'a>(root: PlanRootOpt<'a>, rel: PlanRelOpt<'a>) -> Result<PgSet<'a>, SiftError> {
    let Some((planner, rel)) = sys_ref(root).zip(sys_ref(rel)) else {
        return Ok(PgSet::EMPTY);
    };
    let mut base: *mut sift_abi::PgBitmapset = ptr::null_mut();
    for r in rel.relids() {
        if planner.rel(r).is_some_and(|sub| sub.reloptkind() == sys::RelOptKind::RELOPT_BASEREL) {
            base = pg::bms_add_member(base.cast(), i64::from(r))?.cast();
        }
    }
    // SAFETY: the set is new, in the planner context.
    Ok(unsafe { PgSet::from_raw(base.cast()) })
}
pub fn plan_shape_rs(
    root: PlanRootOpt<'_>,
    input_rel: PlanRelOpt<'_>,
    output_rel: PlanRelOpt<'_>,
) -> Result<bool, SiftError> {
    if !plan_query_ok_rs(root, output_rel)? {
        return Ok(false);
    }
    let Some((planner, input)) = sys_ref(root).zip(sys_ref(input_rel)) else {
        return Ok(false);
    };
    let reloptkind = input.reloptkind();
    if reloptkind != sys::RelOptKind::RELOPT_BASEREL && reloptkind != sys::RelOptKind::RELOPT_OTHER_MEMBER_REL {
        return Ok(false);
    }
    let has_target = sys_ref(output_rel).and_then(|rel| rel.reltarget()).is_some();
    if !input.lateral_relids().is_empty() || !has_target {
        return Ok(false);
    }
    let Some(entry) = planner.rte(input.relid()) else {
        return Ok(false);
    };
    if entry.rtekind() != sys::RTEKind::RTE_RELATION || entry.tablesample().is_some() {
        return Ok(false);
    }
    if !rel_security_ok_impl(required_node(&root.as_ptr().cast())?, planner_node(&input_rel.as_ptr().cast()))? {
        return Ok(false);
    }
    let partitioned = u64::from(entry.relkind() as u8) == RELKIND_PARTITIONED_TABLE;
    Ok((stored_entry(entry) && !entry.inh()) || (partitioned && entry.inh() && !input.part_scheme().is_null()))
}
fn list_has_member(list: PgListRef<'_, Node>, node: PgRef<'_, Node>) -> Result<bool, SiftError> {
    if list.iter().flatten().any(|item| item.as_ptr() == node.as_ptr()) {
        return Ok(true);
    }
    if !list.iter().flatten().any(|item| item.tag() == node.tag()) {
        return Ok(false);
    }
    Ok(pg::list_member(list.as_ptr().cast(), node.as_ptr().cast())? != 0)
}

/// Adds to `keys` the columns of this level that `node` reads outside the grouped expressions.
fn dependent_cols_walk<'a>(
    node: Expr<'a>,
    keys: &mut PgListRef<'a, Node>,
    grouped: PgListRef<'a, Node>,
) -> Result<bool, SiftError> {
    let Some(n) = node else {
        return Ok(false);
    };
    if list_has_member(*keys, n)?
        || matches!(n.tag(), NodeTag::T_Aggref | NodeTag::T_GroupingFunc | NodeTag::T_WindowFunc)
    {
        return Ok(false);
    }
    let is_own_var = n.cast::<sys::Var>().is_some_and(|var| var.varlevelsup() == 0);
    if is_own_var || (list_has_member(grouped, n)? && pg::ast_has_vars(n.as_ptr().cast())? != 0) {
        *keys = pg_lappend_ref(*keys, node)?;
        return Ok(false);
    }
    pg_expr_walk(node, &mut |child| dependent_cols_walk(child, keys, grouped))
}
fn sorted_exprs<'a>(
    clauses: PgListRef<'a, Node>,
    targets: PgListRef<'a, Node>,
) -> Result<PgListRef<'a, Node>, SiftError> {
    clauses
        .of::<sys::SortGroupClause>()
        .try_fold(PgListRef::NIL, |list, clause| pg_lappend_ref(list, exprs::sorted_expr(clause, targets)?))
}
/// The expressions that the grouping of the statement needs from the scan.
pub fn group_exprs_of_rs<'a>(root: PlanRootOpt<'a>) -> Result<PgListRef<'a, Node>, SiftError> {
    let Some((planner, parse)) = sys_ref(root).and_then(|planner| Some((planner, planner.parse()?))) else {
        return Ok(PgListRef::NIL);
    };
    let upper = planner.upper_targets()[sys::UpperRelationKind::UPPERREL_GROUP_AGG.0 as usize];
    // SAFETY: the planner's upper target is NULL or lives with its state.
    let upper_exprs = unsafe { PgRef::from_raw(upper) }.map_or(PgListRef::NIL, |target| target.exprs());
    let grouped = sorted_exprs(parse.group_clause(), parse.target_list())?;
    let mut keys = sorted_exprs(planner.processed_group_clause(), parse.target_list())?;
    if !upper_exprs.is_empty() && parse.grouping_sets().is_empty() {
        dependent_cols_walk(upper_exprs.node(), &mut keys, grouped)?;
    }
    Ok(keys)
}
pub(super) fn scope_parse_rs<'a>(
    cx: McxtRef<'a>,
    text: &CStr,
) -> Result<Result<PgRef<'a, SiftScopeSpecs>, std::ffi::CString>, SiftError> {
    let mut eb = sift_abi::SiftErrBuf::default();
    let Some(parsed) = checked_scope(Some(text), &mut eb) else {
        let msg = sift_pg_base::guard::ErrorText::msg_str(&eb);
        let msg = if msg.is_empty() { "invalid scope option" } else { msg };
        return Ok(Err(std::ffi::CString::new(msg).map_err(|_| SiftError::invariant("invalid scope error text"))?));
    };
    cx.switch(|| {
        let all = unsafe {
            sift_pg_base::pg::planner::live(crate::plan::host::pg::alloc_zero(
                crate::plan::host::client::struct_size(crate::plan::host::fields::SZ_SIFTSCOPESPECS),
            )?)?
        };
        for spec in parsed.iter().take(SIFT_SCOPE_MAX) {
            let mut columns = PgListBuf::<PgRef<'_, c_char>>::new_in(cx);
            for col in &spec.cols {
                columns.push(unsafe { PgRef::from_raw(pstrdup_checked(col)?) })?;
            }
            backend::run::path_properties::materialize_scope(all, spec, columns.into_list())?;
        }
        Ok(Ok(all))
    })
}
#[derive(Default)]
struct ScopeMemoState {
    specs_registered: bool,
    legs_registered: bool,
}
sift_pg_base::pg_backend_local! {
    static SCOPE_MEMO_STATE: RefCell<ScopeMemoState> = RefCell::new(ScopeMemoState::default());
}
pub fn scope_specs_rs(index: &sift_abi::HostRel) -> Result<Option<PgRef<'_, SiftScopeSpecs>>, SiftError> {
    use backend::run::path_properties::{ScopeText, scope_text};
    query::node_fields::count_specs();
    let rmeta = crate::plan::host::inspect::index_relation(unsafe { sift_pg_base::pg::planner::live(index.as_ptr())? });
    let relid = rmeta.oid;
    let relam = rmeta.am;
    let has_rd_index = rmeta.has_index;
    let indrelid = rmeta.index_relid;
    let member_att = rmeta.first_key;
    let cat = query::catalog_oids();
    let col_am = cat.col_am as u32;
    let scope_am = cat.scope_am as u32;
    let tbl_am = cat.table_am as u32;
    let message;
    let text = if relam == scope_am {
        let Some(pairs) = scope_text(index, ScopeText::ScopeIndex)?.filter(|_| member_att > 0) else {
            return Ok(None);
        };
        let attname = pg::attribute_name(indrelid as u64, member_att as i64, 1)?;
        let qid = pg::quote_name(attname.cast())?;
        let column = unsafe { sift_pg_base::guard::cstr_or_empty(qid.cast()) };
        let pairs = pairs.to_str().unwrap_or("");
        message = std::ffi::CString::new(format!("_scope: {column} -> {pairs}"))
            .map_err(|_| crate::plan::bridge::support::err_internal("invalid scope specification"))?;
        Some(message.as_c_str())
    } else if relam == col_am {
        scope_text(index, ScopeText::ColumnIndex)?
    } else if !has_rd_index && relam == tbl_am {
        scope_text(index, ScopeText::Table)?
    } else {
        None
    };
    let Some(text_cstr) = text else { return Ok(None) };
    let text_str = text_cstr.to_str().unwrap_or("");
    if text_str.is_empty() || text_str == "off" {
        return Ok(None);
    }
    if let Some(cached) = backend::run::memos::cached_specs(index, text_cstr)? {
        return Ok(Some(cached));
    }
    let cx = backend::run::memos::specs_context(unsafe { sift_pg_base::pg::context(ptr::null_mut()) })?;
    let specs = match scope_parse_rs(cx, text_cstr)? {
        Ok(specs) => specs,
        Err(msg) => {
            backend::run::scope_error(text_cstr, &msg)?;
            return Ok(None);
        }
    };
    backend::run::memos::publish_specs(relid, cx, text_str, specs)?;
    SCOPE_MEMO_STATE.with(|s| {
        s.borrow_mut().specs_registered = true;
    });
    Ok(Some(specs))
}
pub fn scope_legs_rs(
    index: &sift_abi::HostRel,
    scope: c_int,
    legs: &mut [crate::plan::abi::scope::CSiftScopeLeg; 2],
) -> Result<c_int, SiftError> {
    query::node_fields::count_legs();
    let rmeta = crate::plan::host::inspect::index_relation(unsafe { sift_pg_base::pg::planner::live(index.as_ptr())? });
    let relid = rmeta.oid;
    let (cached, memo_gen) = backend::run::memos::cached_legs(relid, scope, legs)?;
    if let Some(n) = cached {
        return Ok(n);
    }
    let (n, valid) = backend::run::memos::find_legs(index, scope, memo_gen, legs)?;
    if !valid {
        return Ok(n);
    }
    backend::run::memos::publish_legs(relid, memo_gen, scope, n, legs)?;
    SCOPE_MEMO_STATE.with(|s| {
        s.borrow_mut().legs_registered = true;
    });
    Ok(n)
}
