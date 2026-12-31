use crate::plan::consts::{TAG_VAR, TAG_WINDOWFUNC};
use crate::plan::cost::model::{
    SiftCardEst, SiftCardPred, SiftCardStatsView, SiftColCardStats, SiftCostInputs, SiftRsAggChooseWorkersArgs,
    SiftRsAggEstimateCostArgs, SiftRsPbCostParams, SiftSampleGranule, sift_rs_agg_choose_workers,
    sift_rs_agg_cold_share, sift_rs_agg_estimate_cost, sift_rs_card_estimate, sift_rs_card_sample_kept,
};
use crate::plan::host::pg;
use crate::plan::ir::shape_refuse::{
    SiftRsFilterReg, sift_rs_freg_add, sift_rs_freg_count, sift_rs_freg_create, sift_rs_freg_drop,
    sift_rs_freg_truncate,
};
use crate::plan::pb::backend;
use crate::plan::pb::backend::query;
use crate::plan::pb::card::CardQueryBuf;
use crate::plan::pb::{
    PB_TAG_AGGREF as TAG_AGGREF, PB_TAG_GROUPINGFUNC as TAG_GROUPINGFUNC, bms_iter, node_tag, pg_lappend,
    pg_list_make3, pg_pstrdup, pg_pstrdup_c,
};
use core::cell::RefCell;
use core::ffi::{CStr, c_char, c_int, c_void};
use core::ptr::{self, NonNull};
use sift_cost::card_stats::CARD_MAX_PREDS;
use sift_host::SiftError;
use sift_pg_agg_abi::agg::{CSiftAggExt, CSiftAggSpec};
use sift_pg_base::pg::ast::list_iter_ptr;
use sift_pg_base::pg::borrow::PgRef;
use sift_pg_col::scope_options::{
    SiftRsScopeParsed, SiftRsScopeSpecView, sift_rs_scope_parse, sift_rs_scope_parsed_col, sift_rs_scope_parsed_drop,
    sift_rs_scope_parsed_get, sift_rs_scope_parsed_len,
};
const SCP_SCOPE_IN: c_int = 8;
use crate::abi::consts::SIFT_SCOPE_MAX;
use crate::plan::consts::RTE_RELATION_WORD as RTE_RELATION;
use crate::plan::consts::{RELKIND_PARTITIONED_TABLE, RELOPT_BASEREL, RELOPT_OTHER_MEMBER_REL};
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
        let col = crate::plan::host::inlines::sift_card_col(self.as_ptr().cast(), leaf as u64)?;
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
#[repr(C)]
#[derive(Debug)]
pub struct CSiftFilterReg {
    pub own: *mut c_void,
    pub rs: *mut SiftRsFilterReg,
}
pub fn snapshot_cost_params() -> SiftRsPbCostParams {
    let mut out = SiftRsPbCostParams {
        seq_page_cost: 0.0,
        random_page_cost: 0.0,
        cpu_tuple_cost: 0.0,
        cpu_index_tuple_cost: 0.0,
        cpu_operator_cost: 0.0,
        parallel_setup_cost: 0.0,
        parallel_tuple_cost: 0.0,
        effective_cache_pages: 0.0,
        shared_buffers_pages: 0.0,
        work_mem_bytes: 0,
        hash_mem_bytes: 0,
        max_parallel_workers: 0,
        granule_rows: 0,
    };
    let _a = query::guc_snapshot((&raw mut out).cast());
    out
}
pub extern "C" fn sift_agg_cold_share(pages: f64) -> f64 {
    let p = snapshot_cost_params();
    unsafe { sift_rs_agg_cold_share(pages, &raw const p) }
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
        sift_rs_agg_estimate_cost(SiftRsAggEstimateCostArgs {
            inputs: in_ptr,
            params: &p,
            selectivity,
            is_preagg,
            is_streaming,
            fixed_cost,
            n_workers,
            startup_out,
            total_out,
        });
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
        sift_rs_agg_choose_workers(SiftRsAggChooseWorkersArgs {
            inputs: in_ptr,
            params: &p,
            selectivity,
            is_preagg,
            is_streaming,
            fixed_cost,
            max_workers,
            startup_out,
            total_out,
        })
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
    let call_ensure =
        |col: u32| backend::run::path_properties::card_ensure_col(sv.as_ptr() as *mut sift_abi::PgNode, col as u64);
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
pub(super) fn card_estimate_buf(sv: CardStatsView<'_>, cq: &mut CardQueryBuf) -> Result<SiftCardEst, SiftError> {
    card_ensure_query_cols(sv, &cq.preds[..cq.npreds], &[], -1)?;
    let q = cq.as_query();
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
    // SAFETY: `sv` is valid, `q` points into `cq`, and `out` is a valid mutable stack value.
    unsafe { sift_rs_card_estimate(sv.as_ptr(), &raw const q, &raw mut out) };
    Ok(out)
}
pub(super) fn card_sample_kept_buf(
    sv: CardStatsView<'_>,
    cq: &mut CardQueryBuf,
    kept: &mut [bool],
) -> Result<(), SiftError> {
    card_ensure_query_cols(sv, &cq.preds[..cq.npreds], &[], -1)?;
    let q = cq.as_query();
    // SAFETY: `sv` is valid, `q` points into `cq`, and `kept` has `sv.n_sample()` entries.
    unsafe { sift_rs_card_sample_kept(sv.as_ptr(), &q, kept.as_mut_ptr()) };
    Ok(())
}
pub(super) fn freg_create_rs(cx: *mut sift_abi::HostMemCtx) -> Result<*mut sift_abi::PgNode, SiftError> {
    let lim = query::pivot_filters() as u32;
    let rs = sift_rs_freg_create(lim);
    backend::run::path_properties::freg_own(
        cx.cast(),
        rs.cast(),
        (sift_rs_freg_drop as *const ()) as *mut sift_abi::PgNode,
    )
    .inspect_err(|_| unsafe { sift_rs_freg_drop(rs.cast()) })
}
pub unsafe extern "C" fn sift_freg_add(r: *mut CSiftFilterReg, canon: *const c_void, len: u32) -> c_int {
    unsafe {
        let Some(reg) = r.as_ref() else {
            return -1;
        };
        sift_rs_freg_add(reg.rs, canon.cast(), len)
    }
}
pub(crate) unsafe fn freg_count(r: *const CSiftFilterReg) -> c_int {
    unsafe {
        let Some(reg) = r.as_ref() else {
            return 0;
        };
        sift_rs_freg_count(reg.rs)
    }
}
pub(crate) unsafe fn freg_truncate(r: *mut CSiftFilterReg, n: c_int) {
    unsafe {
        if let Some(reg) = r.as_ref() {
            sift_rs_freg_truncate(reg.rs, n);
        }
    }
}
pub fn plan_query_ok_rs(
    root: *mut sift_abi::HostPlannerInfo,
    output_rel: *mut sift_abi::HostRelOptInfo,
) -> Result<bool, SiftError> {
    let g = query::guc_flags();
    let enable_agg = (g.flags & (1 << 0)) != 0;
    let without_sift_agg = (g.flags & (1 << 1)) != 0;
    if !enable_agg || without_sift_agg {
        return Ok(false);
    }
    let pi = query::planner_info(root);
    let parse = pi.parse;
    let qi = query::query_info(parse.cast());
    let has_aggs = (qi.flags & (1 << 0)) != 0;
    let has_distinct_on = (qi.flags & (1 << 3)) != 0;
    let has_target_srfs = (qi.flags & (1 << 2)) != 0;
    if has_distinct_on || has_target_srfs {
        return Ok(false);
    }
    let ql = query::query_lists(parse.cast());
    let tlist = ql.targets;
    let group_clause = ql.groups;
    let distinct_clause = ql.distinct;
    let having_qual = ql.having;
    let jointree = ql.jointree;
    if !has_aggs && group_clause.is_null() && distinct_clause.is_null() {
        return Ok(false);
    }
    let ri = query::rel_info(output_rel.cast());
    if ri.target.is_null() {
        return Ok(false);
    }
    let triple = pg_list_make3(tlist.cast(), having_qual, jointree)?;
    let ca = backend::sift_range::nulled_placeholder(triple, root)?;
    Ok(ca == 0)
}
pub fn plan_fact_ok_rs(
    root: *mut sift_abi::HostPlannerInfo,
    rel: *mut sift_abi::HostRelOptInfo,
) -> Result<bool, SiftError> {
    let ri = query::rel_info(rel.cast());
    let reloptkind = ri.kind;
    let relid = ri.relid;
    let lateral_relids = ri.lateral_relids;
    if reloptkind != RELOPT_BASEREL || !lateral_relids.is_null() {
        return Ok(false);
    }
    let ca = backend::sift_range::unsafe_relation(root, rel, relid)?;
    if ca != 0 {
        return Ok(false);
    }
    let rta = query::planner_rt(root, relid);
    let rte = rta;
    let rti = query::rte_info(rte.cast());
    let inh = (rti.flags & (1 << 0)) != 0;
    let tablesample = rti.sample;
    if inh || !tablesample.is_null() {
        return Ok(false);
    }
    let cb = backend::sift_range::stored_source(root, rel, rte.cast())?;
    Ok(cb != 0)
}
pub fn plan_base_relids_rs(
    root: *mut sift_abi::HostPlannerInfo,
    rel: *mut sift_abi::HostRelOptInfo,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    let ri = query::rel_info(rel.cast());
    let relids = ri.relids;
    let pi = query::planner_info(root);
    let simple_size = pi.array_size as i32;
    let mut base: *mut sift_abi::PgBitmapset = ptr::null_mut();
    for r in unsafe { bms_iter(relids.cast()) } {
        if r < simple_size {
            let pr = query::planner_rel(root, r as i64);
            let sub = pr;
            if !sub.is_null() {
                let sri = query::rel_info(sub.cast());
                if sri.kind == RELOPT_BASEREL {
                    let ba = pg::bms_add_member(base.cast(), r as i64)?;
                    base = ba.cast();
                }
            }
        }
    }
    Ok(base.cast())
}
pub fn plan_shape_rs(
    root: *mut sift_abi::HostPlannerInfo,
    input_rel: *mut sift_abi::HostRelOptInfo,
    output_rel: *mut sift_abi::HostRelOptInfo,
) -> Result<bool, SiftError> {
    if !plan_query_ok_rs(root, output_rel)? {
        return Ok(false);
    }
    let iri = query::rel_info(input_rel.cast());
    let reloptkind = iri.kind;
    let relid = iri.relid;
    let lateral_relids = iri.lateral_relids;
    let part_scheme = iri.partitions;
    if reloptkind != RELOPT_BASEREL && reloptkind != RELOPT_OTHER_MEMBER_REL {
        return Ok(false);
    }
    let ori = query::rel_info(output_rel.cast());
    if !lateral_relids.is_null() || ori.target.is_null() {
        return Ok(false);
    }
    let rta = query::planner_rt(root, relid);
    let rte = rta;
    let rti = query::rte_info(rte.cast());
    let rtekind = rti.kind;
    let relkind = rti.relkind;
    let inh = (rti.flags & (1 << 0)) != 0;
    let tablesample = rti.sample;
    if rtekind != RTE_RELATION || !tablesample.is_null() {
        return Ok(false);
    }
    let ca = backend::sift_range::relation_flags(root, input_rel, rte.cast())?;
    let sec_ok = (ca & 1) != 0;
    let rte_stored = (ca & 2) != 0;
    if !sec_ok {
        return Ok(false);
    }
    Ok((rte_stored && !inh) || (relkind == RELKIND_PARTITIONED_TABLE && inh && !part_scheme.is_null()))
}
#[inline]
fn list_has_member(list: *mut sift_abi::PgList, node: *mut sift_abi::PgNode) -> Result<bool, SiftError> {
    if list.is_null() {
        return Ok(false);
    }
    let target_tag = if !node.is_null() { node_tag(node.cast()) } else { 0 };
    let mut need_equal = false;
    for &elem in crate::plan::host::client::ptr_list_ptrs(list.cast()) {
        if elem == node.cast() {
            return Ok(true);
        }
        if !elem.is_null() && !node.is_null() && node_tag(elem.cast()) == target_tag {
            need_equal = true;
        }
    }
    if !need_equal {
        return Ok(false);
    }
    Ok(pg::list_member(list.cast(), node.cast())? != 0)
}

fn dependent_cols_walk(
    node: *mut sift_abi::PgNode,
    keys: &mut *mut sift_abi::PgList,
    grouped: *mut sift_abi::PgNode,
) -> Result<bool, SiftError> {
    if node.is_null() {
        return Ok(false);
    }
    crate::plan::cte::tree::walk_expr(node, false, &mut |p| {
        if list_has_member((*keys).cast(), p)? {
            return Ok(crate::plan::cte::tree::WalkCtrl::Skip);
        }
        let tag = node_tag(p.cast());
        if tag == TAG_AGGREF || tag == TAG_GROUPINGFUNC || tag == TAG_WINDOWFUNC {
            return Ok(crate::plan::cte::tree::WalkCtrl::Skip);
        }
        let is_top_var = if tag == TAG_VAR {
            let vi = query::var_info(p.cast());
            vi.levelsup == 0 // varlevelsup == 0
        } else {
            false
        };
        let is_grouped_var = if !is_top_var {
            if list_has_member(grouped.cast(), p)? { pg::ast_has_vars(p.cast())? != 0 } else { false }
        } else {
            false
        };
        if is_top_var || is_grouped_var {
            *keys = pg_lappend((*keys).cast(), p.cast())?.cast();
            return Ok(crate::plan::cte::tree::WalkCtrl::Skip);
        }
        Ok(crate::plan::cte::tree::WalkCtrl::Recurse)
    })
}
pub fn group_exprs_of_rs(root: *mut sift_abi::HostPlannerInfo) -> Result<*mut sift_abi::PgNode, SiftError> {
    let pi = query::planner_info(root);
    let parse = pi.parse;
    let proc_gc = pi.group_clause;
    let upper_group_exprs = pi.target_exprs; // upper_targets[UPPERREL_GROUP_AGG]->exprs or NULL
    let ql = query::query_lists(parse.cast());
    let tlist = ql.targets;
    let group_clause = ql.groups;
    let grouping_sets = ql.grouping_sets;
    let ex = pg::sort_expressions(group_clause, tlist.cast())?;
    let grouped = ex;
    let mut keys = ptr::null_mut::<sift_abi::PgList>();
    for i_item in unsafe { list_iter_ptr::<sift_abi::PgNode>(proc_gc.cast()) } {
        let sgc = i_item;
        let ge = pg::sort_expression(sgc, tlist.cast())?;
        keys = pg_lappend(keys.cast(), ge)?.cast();
    }
    if !upper_group_exprs.is_null() && grouping_sets.is_null() {
        let _ = dependent_cols_walk(upper_group_exprs.cast(), &mut keys, grouped)?;
    }
    Ok(keys.cast())
}
struct ScopeParsed(NonNull<SiftRsScopeParsed>);
impl Drop for ScopeParsed {
    fn drop(&mut self) {
        // SAFETY: `self.0` was returned by `sift_rs_scope_parse` and is dropped once.
        unsafe { sift_rs_scope_parsed_drop(self.0.as_ptr().cast()) };
    }
}
pub fn scope_parse_rs(text: &CStr) -> Result<Result<*mut sift_abi::PgNode, *const c_char>, SiftError> {
    let mut eb = sift_abi::SiftErrBuf::default();
    let mut parsed = ptr::null_mut();
    // SAFETY: `text` is a valid C string; `parsed` and `eb` are valid out-parameters.
    let st = unsafe { sift_rs_scope_parse(text.as_ptr(), &raw mut parsed, &mut eb) };
    let owned = NonNull::new(parsed).map(ScopeParsed);
    let (sift_abi::SiftStatus::Ok, Some(owned)) = (st, owned) else {
        let msg = if eb.msg[0] != 0 {
            let len = (eb.msg_len as usize).min(eb.msg.len());
            core::str::from_utf8(&eb.msg[..len]).unwrap_or("invalid scope option")
        } else {
            "invalid scope option"
        };
        return Ok(Err(pg_pstrdup(msg)?));
    };
    Ok(Ok(materialize_scope_parsed(&owned)?))
}
fn materialize_scope_parsed(parsed: &ScopeParsed) -> Result<*mut sift_abi::PgNode, SiftError> {
    let raw = parsed.0.as_ptr();
    let all = backend::run::path_properties::new_specs()?;
    // SAFETY: `parsed` owns a live `SiftRsScopeParsed` handle.
    let n = (unsafe { sift_rs_scope_parsed_len(raw) } as usize).min(SIFT_SCOPE_MAX);
    for i in 0..n {
        let mut view = SiftRsScopeSpecView {
            key_name: ptr::null(),
            fk: ptr::null(),
            rel: Default::default(),
            has_joined: false,
            joined: Default::default(),
            has_via: false,
            via: Default::default(),
            ncols: 0,
            max_multiplicity: 0.0,
            raw_text: ptr::null(),
        };
        if !unsafe { sift_rs_scope_parsed_get(raw, i as i32, &raw mut view) } {
            break;
        }
        let mut cols_list: *mut sift_abi::PgNode = ptr::null_mut();
        for c in 0..view.ncols {
            let col = unsafe { sift_rs_scope_parsed_col(raw, i as i32, c) };
            if !col.is_null() {
                let dup = pg_pstrdup_c(col)?;
                cols_list = pg_lappend(cols_list, dup.cast())?;
            }
        }
        backend::run::path_properties::materialize_scope(all, (&raw const view) as *mut sift_abi::PgNode, cols_list)?;
    }
    Ok(all)
}
#[derive(Default)]
struct ScopeMemoState {
    specs_registered: bool,
    legs_registered: bool,
}
sift_pg_base::pg_backend_local! {
    static SCOPE_MEMO_STATE: RefCell<ScopeMemoState> = RefCell::new(ScopeMemoState::default());
}
pub fn scope_specs_rs(index: *mut sift_abi::HostRel) -> Result<*mut sift_abi::PgNode, SiftError> {
    query::node_fields::count_specs();
    let rmeta = crate::plan::host::inspect::index_relation(index.cast());
    let relid = rmeta.oid;
    let relam = rmeta.am;
    let has_rd_index = rmeta.has_index;
    let indrelid = rmeta.index_relid;
    let member_att = rmeta.first_key;
    let cat = query::catalog_oids();
    let col_am = cat.col_am as u32;
    let scope_am = cat.scope_am as u32;
    let tbl_am = cat.table_am as u32;
    let text_ptr: *const c_char = if relam == scope_am {
        let pair_text = backend::run::path_properties::scope_pairs(index.cast())?;
        let pairs = pair_text.cast::<c_char>();
        if pairs.is_null() || member_att <= 0 {
            return Ok(ptr::null_mut());
        }
        let attname = pg::attribute_name(indrelid as u64, member_att as i64, 1)?.cast::<core::ffi::c_char>();
        let qid = pg::quote_name(attname.cast())?.cast::<core::ffi::c_char>();
        let message = backend::run::path_properties::scope_message(qid.cast(), pairs.cast())?;
        message.cast()
    } else if relam == col_am {
        let options = backend::run::path_properties::column_scope(index.cast())?;
        options.cast()
    } else if !has_rd_index && relam == tbl_am {
        let options = backend::run::path_properties::table_scope(index.cast())?;
        options.cast()
    } else {
        return Ok(ptr::null_mut());
    };
    if text_ptr.is_null() {
        return Ok(ptr::null_mut());
    }
    let text_cstr = unsafe { CStr::from_ptr(text_ptr) };
    let text_str = text_cstr.to_str().unwrap_or("");
    if text_str.is_empty() || text_str == "off" {
        return Ok(ptr::null_mut());
    }
    let cached = backend::run::path_properties::cached_specs(relid, text_ptr as *mut sift_abi::PgNode)?;
    if !cached.is_null() {
        return Ok(cached);
    }
    let cx = backend::run::path_properties::specs_context()?;
    let _mcxt = unsafe { sift_pg_base::pg::PgMcxtGuard::switch(cx.cast()) };
    let specs = match scope_parse_rs(text_cstr)? {
        Ok(s) => s,
        Err(parse_err) => {
            drop(_mcxt);
            backend::run::scope_error(text_ptr as *mut sift_abi::PgNode, parse_err as *mut sift_abi::PgNode)?;
            return Ok(ptr::null_mut());
        }
    };
    let kept_text = pg_pstrdup(text_str)?;
    drop(_mcxt);
    backend::run::path_properties::publish_specs(relid, cx.cast(), kept_text.cast(), specs)?;
    SCOPE_MEMO_STATE.with(|s| {
        s.borrow_mut().specs_registered = true;
    });
    Ok(specs)
}
pub fn scope_legs_rs(
    index: *mut sift_abi::HostRel,
    scope: c_int,
    legs: *mut sift_abi::PgNode,
) -> Result<c_int, SiftError> {
    query::node_fields::count_legs();
    let rmeta = crate::plan::host::inspect::index_relation(index.cast());
    let relid = rmeta.oid;
    let (cached, memo_gen) = backend::run::path_properties::cached_legs(relid, scope, legs)?;
    if let Some(n) = cached {
        return Ok(n);
    }
    let (n, valid) = backend::run::path_properties::find_legs(index.cast(), scope, memo_gen, legs)?;
    if !valid {
        return Ok(n);
    }
    backend::run::path_properties::publish_legs(relid, memo_gen, scope, n, legs)?;
    SCOPE_MEMO_STATE.with(|s| {
        s.borrow_mut().legs_registered = true;
    });
    Ok(n)
}
