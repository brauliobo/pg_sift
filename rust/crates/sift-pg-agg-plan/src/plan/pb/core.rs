//! Replaces `src/host_pg/plan_bridge.c` (sections 1-3 and 5):
//! cost GUC snapshot & cost model wrappers, zero-I/O cardinality wrappers,
//! `SiftFilterReg`, PG plan-shape predicates, and scope option/leg memos.

use crate::plan::host::pg;
use crate::plan::pb::backend;
use crate::plan::pb::backend::query;

use core::cell::RefCell;
use core::ffi::{CStr, c_char, c_int, c_void};
use core::ptr;

use sift_cost::card_stats::CARD_MAX_PREDS;
use sift_host::SiftError;

use crate::plan::cost::model::{
    SiftCardEst, SiftCardQuery, SiftCardStatsView, SiftCostInputs, SiftRsPbCostParams,
    sift_rs_agg_choose_workers, sift_rs_agg_cold_share, sift_rs_agg_estimate_cost,
    sift_rs_card_estimate, sift_rs_card_sample_kept,
};
use crate::plan::ir::shape_refuse::{
    SiftRsFilterReg, sift_rs_freg_add, sift_rs_freg_count, sift_rs_freg_create, sift_rs_freg_drop,
    sift_rs_freg_truncate,
};
use sift_pg_col::scope_options::{
    SiftRsScopeParsed, SiftRsScopeSpecView, sift_rs_scope_parse, sift_rs_scope_parsed_col,
    sift_rs_scope_parsed_drop, sift_rs_scope_parsed_get, sift_rs_scope_parsed_len,
};

use crate::plan::consts::{TAG_VAR, TAG_WINDOWFUNC};
use crate::plan::pb::PB_TAG_AGGREF as TAG_AGGREF;
use crate::plan::pb::PB_TAG_GROUPINGFUNC as TAG_GROUPINGFUNC;
use crate::plan::pb::bms_next_member;
use crate::plan::pb::list_len;
use crate::plan::pb::list_nth;
use crate::plan::pb::node_tag;
use crate::plan::pb::pg_expr_walk;
use crate::plan::pb::pg_lappend;
use crate::plan::pb::pg_list_make3;
use crate::plan::pb::pg_mcxt_switch;
use crate::plan::pb::pg_pstrdup;
use crate::plan::pb::pg_pstrdup_c;

const SCP_SCOPE_IN: c_int = 8;
#[allow(unused_imports)]
use crate::abi::consts::SIFT_SCOPE_MAX;
use crate::plan::consts::{
    RELKIND_PARTITIONED_TABLE, RELOPT_BASEREL, RELOPT_OTHER_MEMBER_REL,
    RTE_RELATION_WORD as RTE_RELATION,
};

/// C-ABI layout of `struct SiftFilterReg` (matches `plan_bridge.c`).
#[repr(C)]
#[derive(Debug)]
pub struct CSiftFilterReg {
    pub own: *mut c_void,
    pub rs: *mut SiftRsFilterReg,
}

// ============================================================================
// 1. Cost GUC Snapshot & Cost Model (non-throwing, direct C-ABI exports)
// ============================================================================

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

/// Direct C-ABI replacement for `sift_agg_cold_share`.
#[unsafe(no_mangle)]
pub extern "C" fn sift_agg_cold_share(pages: f64) -> f64 {
    let p = snapshot_cost_params();
    // SAFETY: `&p` is a valid stack `SiftRsPbCostParams`.
    unsafe { sift_rs_agg_cold_share(pages, &raw const p) }
}

/// Direct C-ABI replacement for `sift_agg_estimate_cost`.
///
/// # Safety
/// `in_ptr`, `startup_out`, and `total_out` must be valid pointers.
#[allow(clippy::too_many_arguments)]
#[unsafe(no_mangle)]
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
    // SAFETY: caller upholds pointer validity contract.
    unsafe {
        sift_rs_agg_estimate_cost(
            in_ptr,
            &raw const p,
            selectivity,
            is_preagg,
            is_streaming,
            fixed_cost,
            n_workers,
            startup_out,
            total_out,
        );
    }
}

/// Direct C-ABI replacement for `sift_agg_choose_workers`.
///
/// # Safety
/// `in_ptr`, `startup_out`, and `total_out` must be valid pointers.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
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
    // SAFETY: caller upholds pointer validity contract.
    unsafe {
        sift_rs_agg_choose_workers(
            in_ptr,
            &raw const p,
            selectivity,
            is_preagg,
            is_streaming,
            fixed_cost,
            max_workers,
            startup_out,
            total_out,
        )
    }
}

// ============================================================================
// 2. Zero-I/O Cardinality Estimator
// ============================================================================

fn card_ensure_query_cols(
    s: *const SiftCardStatsView,
    q: *const SiftCardQuery,
) -> Result<(), SiftError> {
    // SAFETY: pointer, alignment, and lifetime invariants are upheld by the surrounding bounds checks.
    unsafe {
        let (Some(sv), Some(qv)) = (s.as_ref(), q.as_ref()) else {
            return Ok(());
        };
        if sv.ensure_col.is_none() {
            return Ok(());
        }
        let call_ensure = |col: u32| -> Result<(), SiftError> {
            backend::run::path_properties::card_ensure_col(s.cast_mut().cast(), col as u64)
        };
        let npreds = (qv.npreds as usize).min(CARD_MAX_PREDS);
        if !qv.preds.is_null() {
            let preds = core::slice::from_raw_parts(qv.preds, npreds);
            for pred in preds {
                if pred.kind != SCP_SCOPE_IN && (pred.col as u32) < sv.ncols {
                    call_ensure(pred.col as u32)?;
                }
            }
        }
        if !qv.payload_cols.is_null() && qv.npayload > 0 {
            let pcols = core::slice::from_raw_parts(qv.payload_cols, qv.npayload as usize);
            for &col_u16 in pcols {
                let col = col_u16 as u32;
                if col < sv.ncols {
                    call_ensure(col)?;
                }
            }
        }
        if qv.lead_col >= 0 && (qv.lead_col as u32) < sv.ncols {
            call_ensure(qv.lead_col as u32)?;
        }
        Ok(())
    }
}

pub fn card_estimate_rs(
    s: *const SiftCardStatsView,
    q: *const SiftCardQuery,
    out: *mut SiftCardEst,
) -> Result<(), SiftError> {
    card_ensure_query_cols(s, q)?;
    // SAFETY: caller upholds pointer validity for `s`, `q`, `out`.
    unsafe { sift_rs_card_estimate(s, q, out) };
    Ok(())
}

pub fn card_sample_kept_rs(
    s: *const SiftCardStatsView,
    q: *const SiftCardQuery,
    kept: *mut bool,
) -> Result<(), SiftError> {
    card_ensure_query_cols(s, q)?;
    // SAFETY: caller upholds pointer validity for `s`, `q`, `kept`.
    unsafe { sift_rs_card_sample_kept(s, q, kept) };
    Ok(())
}

// ============================================================================
// 3. FilterReg & PG Plan-Shape Predicates
// ============================================================================

pub(super) fn freg_create_rs(cx: *mut c_void) -> Result<*mut c_void, SiftError> {
    let lim = query::pivot_filters() as u32;
    let rs = sift_rs_freg_create(lim);
    backend::run::path_properties::freg_own(
        cx,
        rs.cast(),
        sift_rs_freg_drop as *const () as *mut c_void,
    )
    .inspect_err(|_| unsafe { sift_rs_freg_drop(rs.cast()) })
}

/// Direct C-ABI replacement for `sift_freg_add`.
///
/// # Safety
/// `r` must be a valid `CSiftFilterReg`; `canon` must hold `len` bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_freg_add(
    r: *mut CSiftFilterReg,
    canon: *const c_void,
    len: u32,
) -> c_int {
    // SAFETY: caller passes valid `r`.
    let Some(reg) = (unsafe { r.as_ref() }) else {
        return -1;
    };
    // SAFETY: `reg.rs` is owned for the lifetime of `r`.
    unsafe { sift_rs_freg_add(reg.rs, canon, len) }
}

/// Direct C-ABI replacement for `sift_freg_count`.
///
/// # Safety
/// `r` must be null or a valid `CSiftFilterReg`.
pub unsafe extern "C" fn sift_freg_count(r: *const CSiftFilterReg) -> c_int {
    // SAFETY: caller passes null or valid `r`.
    let Some(reg) = (unsafe { r.as_ref() }) else {
        return 0;
    };
    // SAFETY: `reg.rs` is owned for the lifetime of `r`.
    unsafe { sift_rs_freg_count(reg.rs) }
}

/// Direct C-ABI replacement for `sift_freg_truncate`.
///
/// # Safety
/// `r` must be null or a valid `CSiftFilterReg`.
pub unsafe extern "C" fn sift_freg_truncate(r: *mut CSiftFilterReg, n: c_int) {
    // SAFETY: caller passes null or valid `r`.
    if let Some(reg) = unsafe { r.as_ref() } {
        // SAFETY: `reg.rs` is owned for the lifetime of `r`.
        unsafe { sift_rs_freg_truncate(reg.rs, n) };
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
    let qi = query::query_info(parse);
    let has_aggs = (qi.flags & (1 << 0)) != 0;
    let has_distinct_on = (qi.flags & (1 << 3)) != 0;
    let has_target_srfs = (qi.flags & (1 << 2)) != 0;
    if has_distinct_on || has_target_srfs {
        return Ok(false);
    }
    let ql = query::query_lists(parse);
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
        // reltarget == NULL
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
    let rti = query::rte_info(rte);
    let inh = (rti.flags & (1 << 0)) != 0;
    let tablesample = rti.sample;
    if inh || !tablesample.is_null() {
        return Ok(false);
    }
    let cb = backend::sift_range::stored_source(root, rel, rte)?;
    Ok(cb != 0)
}

pub fn plan_base_relids_rs(
    root: *mut sift_abi::HostPlannerInfo,
    rel: *mut sift_abi::HostRelOptInfo,
) -> Result<*mut c_void, SiftError> {
    let ri = query::rel_info(rel.cast());
    let relids = ri.relids;
    let pi = query::planner_info(root);
    let simple_size = pi.array_size as i32;

    let mut base: *mut sift_abi::PgBitmapset = ptr::null_mut();
    let mut r = -1;
    loop {
        r = bms_next_member(relids, r);
        if r < 0 {
            break;
        }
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
    let rti = query::rte_info(rte);
    let rtekind = rti.kind;
    let relkind = rti.relkind;
    let inh = (rti.flags & (1 << 0)) != 0;
    let tablesample = rti.sample;
    if rtekind != RTE_RELATION || !tablesample.is_null() {
        return Ok(false);
    }
    let ca = backend::sift_range::relation_flags(root, input_rel, rte)?;
    let sec_ok = (ca & 1) != 0;
    let rte_stored = (ca & 2) != 0;
    if !sec_ok {
        return Ok(false);
    }
    Ok((rte_stored && !inh)
        || (relkind == RELKIND_PARTITIONED_TABLE && inh && !part_scheme.is_null()))
}

fn dependent_cols_walk(
    node: *mut c_void,
    keys: &mut *mut sift_abi::PgList,
    grouped: *mut c_void,
) -> Result<bool, SiftError> {
    if node.is_null() {
        return Ok(false);
    }
    if pg::list_member((*keys).cast(), node)? != 0 {
        return Ok(false);
    }
    let tag = node_tag(node);
    if tag == TAG_AGGREF || tag == TAG_GROUPINGFUNC || tag == TAG_WINDOWFUNC {
        return Ok(false);
    }
    let is_top_var = if tag == TAG_VAR {
        let vi = query::var_info(node);
        vi.levelsup == 0 // varlevelsup == 0
    } else {
        false
    };
    let is_grouped_var = if !is_top_var {
        if pg::list_member(grouped, node)? != 0 {
            pg::ast_has_vars(node)? != 0
        } else {
            false
        }
    } else {
        false
    };
    if is_top_var || is_grouped_var {
        *keys = pg_lappend((*keys).cast(), node)?.cast();
        return Ok(false);
    }
    pg_expr_walk(node, &mut |child| dependent_cols_walk(child, keys, grouped))
}

pub fn group_exprs_of_rs(root: *mut sift_abi::HostPlannerInfo) -> Result<*mut c_void, SiftError> {
    let pi = query::planner_info(root);
    let parse = pi.parse;
    let proc_gc = pi.group_clause;
    let upper_group_exprs = pi.target_exprs; // upper_targets[UPPERREL_GROUP_AGG]->exprs or NULL
    let ql = query::query_lists(parse);
    let tlist = ql.targets;
    let group_clause = ql.groups;
    let grouping_sets = ql.grouping_sets;

    let ex = pg::sort_expressions(group_clause, tlist.cast())?;
    let grouped = ex;

    let mut keys = ptr::null_mut::<sift_abi::PgList>();
    let n = list_len(proc_gc.cast());
    for i in 0..n {
        let sgc = list_nth(proc_gc.cast(), i);
        let ge = pg::sort_expression(sgc, tlist.cast())?;
        keys = pg_lappend(keys.cast(), ge)?.cast();
    }
    if !upper_group_exprs.is_null() && grouping_sets.is_null() {
        let _ = dependent_cols_walk(upper_group_exprs.cast(), &mut keys, grouped)?;
    }
    Ok(keys.cast())
}

// ============================================================================
// 5. Scope Option Parser & Leg Memo
// ============================================================================

pub fn scope_parse_rs(
    text: *const c_char,
    err_out: *mut *const c_char,
) -> Result<*mut c_void, SiftError> {
    // SAFETY: pointer, alignment, and lifetime invariants are upheld by the surrounding bounds checks.
    unsafe {
        let mut eb = sift_abi::SiftErrBuf::zeroed();
        let mut parsed = ptr::null_mut();
        let st = sift_rs_scope_parse(text, &raw mut parsed, &raw mut eb);
        if st != sift_abi::SiftStatus::Ok || parsed.is_null() {
            let msg = if eb.msg[0] != 0 {
                let len = (eb.msg_len as usize).min(eb.msg.len());
                core::str::from_utf8(&eb.msg[..len]).unwrap_or("invalid scope option")
            } else {
                "invalid scope option"
            };
            if !parsed.is_null() {
                sift_rs_scope_parsed_drop(parsed.cast());
            }
            let dup = pg_pstrdup(msg)?;
            sift_pg_base::guard::write_opt(err_out, dup);
            return Ok(ptr::null_mut());
        }
        let res = materialize_scope_parsed(parsed);
        sift_rs_scope_parsed_drop(parsed.cast());
        res
    }
}

fn materialize_scope_parsed(parsed: *mut SiftRsScopeParsed) -> Result<*mut c_void, SiftError> {
    // SAFETY: pointer, alignment, and lifetime invariants are upheld by the surrounding bounds checks.
    unsafe {
        let all = backend::run::path_properties::new_specs()?;

        let n = (sift_rs_scope_parsed_len(parsed) as usize).min(SIFT_SCOPE_MAX);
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
            if !sift_rs_scope_parsed_get(parsed, i as c_int, &raw mut view) {
                break;
            }
            let mut cols_list: *mut c_void = ptr::null_mut();
            for c in 0..view.ncols {
                let col = sift_rs_scope_parsed_col(parsed, i as c_int, c);
                if !col.is_null() {
                    let dup = pg_pstrdup_c(col)?;
                    cols_list = pg_lappend(cols_list, dup.cast())?;
                }
            }
            backend::run::path_properties::materialize_scope(
                all,
                (&raw const view).cast_mut().cast(),
                cols_list,
            )?;
        }
        Ok(all)
    }
}

#[derive(Default)]
struct ScopeMemoState {
    specs_registered: bool,
    legs_registered: bool,
}

thread_local! {
    static SCOPE_MEMO_STATE: RefCell<ScopeMemoState> = RefCell::new(ScopeMemoState::default());
}

pub fn scope_specs_rs(index: *mut sift_abi::HostRel) -> Result<*mut c_void, SiftError> {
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
        let attname =
            pg::attribute_name(indrelid as u64, member_att as i64, 1)?.cast::<core::ffi::c_char>();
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
    // SAFETY: `text_ptr` is a valid NUL-terminated C string.
    let text_str = unsafe { CStr::from_ptr(text_ptr) }.to_str().unwrap_or("");
    if text_str.is_empty() || text_str == "off" {
        return Ok(ptr::null_mut());
    }

    // Lookup in C-backed specs_memo ring (keeps SIFT_SCOPE_MEMO_KIND integration intact)
    let cached = backend::run::path_properties::cached_specs(relid, text_ptr.cast_mut().cast())?;
    if !cached.is_null() {
        return Ok(cached);
    }

    let cx = backend::run::path_properties::specs_context()?;
    let old = pg_mcxt_switch(cx.cast())?;
    let mut parse_err = ptr::null();
    let specs_res = scope_parse_rs(text_ptr, &raw mut parse_err);
    let specs = match specs_res {
        Ok(s) => s,
        Err(e) => {
            let _ = pg_mcxt_switch(old);
            return Err(e);
        }
    };
    if specs.is_null() {
        let _ = pg_mcxt_switch(old);
        backend::run::scope_error(text_ptr.cast_mut().cast(), parse_err.cast_mut().cast())?;
        return Ok(ptr::null_mut());
    }
    let kept_text = match pg_pstrdup(text_str) {
        Ok(t) => t,
        Err(e) => {
            let _ = pg_mcxt_switch(old);
            return Err(e);
        }
    };
    let _ = pg_mcxt_switch(old)?;

    backend::run::path_properties::publish_specs(relid, cx.cast(), kept_text.cast(), specs)?;
    SCOPE_MEMO_STATE.with(|s| {
        s.borrow_mut().specs_registered = true;
    });
    Ok(specs)
}

pub fn scope_legs_rs(
    index: *mut sift_abi::HostRel,
    scope: c_int,
    legs: *mut c_void,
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
