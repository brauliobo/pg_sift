//! Replaces `src/host_pg/plan_bridge.c` (sections 1-3 and 5):
//! cost GUC snapshot & cost model wrappers, zero-I/O cardinality wrappers,
//! `SiftFilterReg`, PG plan-shape predicates, and scope option/leg memos.

use core::cell::RefCell;
use core::ffi::{CStr, c_char, c_int, c_void};
use core::ptr;

use sift_cost::card_stats::CARD_MAX_PREDS;
use sift_host::SiftError;

use crate::agg_plan_ffi::cost::{
    SiftCardEst, SiftCardQuery, SiftCardStatsView, SiftCostInputs, SiftRsPbCostParams,
    sift_rs_agg_choose_workers, sift_rs_agg_cold_share, sift_rs_agg_estimate_cost,
    sift_rs_card_estimate, sift_rs_card_sample_kept,
};
use crate::agg_plan_ffi::scope::{
    SiftRsScopeParsed, SiftRsScopeSpecView, sift_rs_scope_parse, sift_rs_scope_parsed_col,
    sift_rs_scope_parsed_drop, sift_rs_scope_parsed_get, sift_rs_scope_parsed_len,
};
use crate::agg_plan_ffi::shape_refuse::{
    SiftRsFilterReg, sift_rs_freg_add, sift_rs_freg_count, sift_rs_freg_create, sift_rs_freg_drop,
    sift_rs_freg_truncate,
};

use super::{
    PB_CALL_CARD_ESTIMATE, PB_CALL_FREG_CREATE, PB_CALL_GROUP_EXPRS_OF, PB_CALL_PLAN_BASE_RELIDS,
    PB_CALL_PLAN_FACT_OK, PB_CALL_PLAN_QUERY_OK, PB_CALL_PLAN_SHAPE, PB_CALL_SCOPE_LEGS,
    PB_CALL_SCOPE_PARSE, PB_CALL_SCOPE_SPECS, PBO_BMS, PBO_CARD_ENSURE_COL, PBO_CAT_STR,
    PBO_EREPORT, PBO_EXPR_EXTRACT, PBO_FREG_OWN, PBO_LIST, PBO_MEM, PBO_PRED, PBO_SCOPE_MEMO_PG,
    PBO_SIFT_PLAN_CALL, PBQ_CATALOG_OIDS, PBQ_GUC_FLAGS, PBQ_GUC_SNAPSHOT, PBQ_LIMIT_VAL,
    PBQ_PLANNER_INFO, PBQ_PLANNER_REL, PBQ_PLANNER_RT, PBQ_QUERY_INFO, PBQ_QUERY_LISTS,
    PBQ_REL_INFO, PBQ_REL_META, PBQ_RTE_INFO, PBQ_VAR_INFO, SiftPbLeafArgs, TAG_AGGREF,
    TAG_GROUPINGFUNC, TAG_VAR, TAG_WINDOWFUNC, bms_next_member, list_len, list_nth, node_tag,
    pb_op, pb_q, pg_cat_str, pg_expr_walk, pg_lappend, pg_list_make3, pg_mcxt_switch, pg_pstrdup,
    pg_pstrdup_c,
};

const SCP_SCOPE_IN: c_int = 8;
const SIFT_SCOPE_MAX: usize = 4;
const RELOPT_BASEREL: u64 = 0;
const RELOPT_OTHER_MEMBER_REL: u64 = 2;
const RTE_RELATION: u64 = 0;
const RELKIND_PARTITIONED_TABLE: u64 = b'p' as u64;

/// C-ABI layout of `struct SiftFilterReg` (matches `plan_bridge.c`).
#[repr(C)]
pub struct CSiftFilterReg {
    pub own: *mut c_void,
    pub rs: *mut SiftRsFilterReg,
}

// ============================================================================
// 1. Cost GUC Snapshot & Cost Model (non-throwing, direct C-ABI exports)
// ============================================================================

pub(crate) fn snapshot_cost_params() -> SiftRsPbCostParams {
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
    let a = super::pb_q1(PBQ_GUC_SNAPSHOT, (&raw mut out).cast());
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
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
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
    // SAFETY: `s` and `q` are null-checked before reading.
    let (Some(sv), Some(qv)) = (unsafe { s.as_ref() }, unsafe { q.as_ref() }) else {
        return Ok(());
    };
    if sv.ensure_col.is_none() {
        return Ok(());
    }
    let call_ensure = |col: u32| -> Result<(), SiftError> {
        let mut a = SiftPbLeafArgs::default();
        a.p[0] = s.cast_mut().cast();
        a.u[0] = col as u64;
        pb_op(PBO_CARD_ENSURE_COL, &mut a)
    };
    let npreds = (qv.npreds as usize).min(CARD_MAX_PREDS);
    if !qv.preds.is_null() {
        // SAFETY: `qv.preds` holds `npreds` readable `SiftCardPred`.
        let preds = unsafe { core::slice::from_raw_parts(qv.preds, npreds) };
        for pred in preds {
            if pred.kind != SCP_SCOPE_IN && (pred.col as u32) < sv.ncols {
                call_ensure(pred.col as u32)?;
            }
        }
    }
    if !qv.payload_cols.is_null() && qv.npayload > 0 {
        // SAFETY: `qv.payload_cols` holds `qv.npayload` readable `u16` column indices.
        let pcols = unsafe { core::slice::from_raw_parts(qv.payload_cols, qv.npayload as usize) };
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

pub(crate) fn card_estimate_rs(
    s: *const SiftCardStatsView,
    q: *const SiftCardQuery,
    out: *mut SiftCardEst,
) -> Result<(), SiftError> {
    card_ensure_query_cols(s, q)?;
    // SAFETY: caller upholds pointer validity for `s`, `q`, `out`.
    unsafe { sift_rs_card_estimate(s, q, out) };
    Ok(())
}

pub(crate) fn card_sample_kept_rs(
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

fn freg_create_rs(cx: *mut c_void) -> Result<*mut c_void, SiftError> {
    let mut lim_a = SiftPbLeafArgs::default();
    lim_a.u[0] = 0; // pivot_filters
    let lim = pb_q(PBQ_LIMIT_VAL, &mut lim_a) as u32;
    let rs = sift_rs_freg_create(lim);
    let mut a = SiftPbLeafArgs::default();
    a.p[0] = cx;
    a.p[1] = rs.cast();
    a.p[2] = sift_rs_freg_drop as *const () as *mut c_void;
    if let Err(e) = pb_op(PBO_FREG_OWN, &mut a) {
        // SAFETY: `rs` was created by `sift_rs_freg_create` and not yet owned by PG.
        unsafe { sift_rs_freg_drop(rs.cast()) };
        return Err(e);
    }
    Ok(a.p[0])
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
#[unsafe(no_mangle)]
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
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_freg_truncate(r: *mut CSiftFilterReg, n: c_int) {
    // SAFETY: caller passes null or valid `r`.
    if let Some(reg) = unsafe { r.as_ref() } {
        // SAFETY: `reg.rs` is owned for the lifetime of `r`.
        unsafe { sift_rs_freg_truncate(reg.rs, n) };
    }
}

pub(crate) fn plan_query_ok_rs(
    root: *mut c_void,
    output_rel: *mut c_void,
) -> Result<bool, SiftError> {
    let g = super::pb_q0(PBQ_GUC_FLAGS);
    let enable_agg = (g.u[0] & (1 << 0)) != 0;
    let without_sift_agg = (g.u[0] & (1 << 1)) != 0;
    if !enable_agg || without_sift_agg {
        return Ok(false);
    }
    let pi = super::pb_q1(PBQ_PLANNER_INFO, root);
    let parse = pi.p[0];
    let qi = super::pb_q1(PBQ_QUERY_INFO, parse);
    let has_aggs = (qi.u[1] & (1 << 0)) != 0;
    let has_distinct_on = (qi.u[1] & (1 << 3)) != 0;
    let has_target_srfs = (qi.u[1] & (1 << 2)) != 0;
    if has_distinct_on || has_target_srfs {
        return Ok(false);
    }
    let ql = super::pb_q1(PBQ_QUERY_LISTS, parse);
    let tlist = ql.p[0];
    let group_clause = ql.p[1];
    let distinct_clause = ql.p[3];
    let having_qual = ql.p[4];
    let jointree = ql.p[6];
    if !has_aggs && group_clause.is_null() && distinct_clause.is_null() {
        return Ok(false);
    }
    let ri = super::pb_q1(PBQ_REL_INFO, output_rel);
    if ri.p[1].is_null() {
        // reltarget == NULL
        return Ok(false);
    }
    let triple = pg_list_make3(tlist, having_qual, jointree)?;
    let ca = super::pb_op2(PBO_SIFT_PLAN_CALL, 0, triple, root)?;
    Ok(ca.u[0] == 0)
}

pub(crate) fn plan_fact_ok_rs(root: *mut c_void, rel: *mut c_void) -> Result<bool, SiftError> {
    let ri = super::pb_q1(PBQ_REL_INFO, rel);
    let reloptkind = ri.u[0];
    let relid = ri.u[1];
    let lateral_relids = ri.p[2];
    if reloptkind != RELOPT_BASEREL || !lateral_relids.is_null() {
        return Ok(false);
    }
    let mut ca = SiftPbLeafArgs::default();
    ca.u[0] = 1; // agg_query_has_rls(root) || !agg_rel_security_ok(root, rel) || reads_other_score
    ca.p[0] = root;
    ca.p[1] = rel;
    ca.u[1] = relid;
    pb_op(PBO_SIFT_PLAN_CALL, &mut ca)?;
    if ca.u[0] != 0 {
        return Ok(false);
    }
    let rta = super::pb_q_sub(PBQ_PLANNER_RT, root, relid);
    let rte = rta.p[0];
    let rti = super::pb_q1(PBQ_RTE_INFO, rte);
    let inh = (rti.u[2] & (1 << 0)) != 0;
    let tablesample = rti.p[0];
    if inh || !tablesample.is_null() {
        return Ok(false);
    }
    let cb = super::pb_op3(PBO_SIFT_PLAN_CALL, 2, root, rel, rte)?;
    Ok(cb.u[0] != 0)
}

pub(crate) fn plan_base_relids_rs(
    root: *mut c_void,
    rel: *mut c_void,
) -> Result<*mut c_void, SiftError> {
    let ri = super::pb_q1(PBQ_REL_INFO, rel);
    let relids = ri.p[0];
    let pi = super::pb_q1(PBQ_PLANNER_INFO, root);
    let simple_size = pi.i[0] as i32;

    let mut base: *mut c_void = ptr::null_mut();
    let mut r = -1;
    loop {
        r = bms_next_member(relids, r);
        if r < 0 {
            break;
        }
        if r < simple_size {
            let pr = super::pb_q_i0(PBQ_PLANNER_REL, root, r as i64);
            let sub = pr.p[0];
            if !sub.is_null() {
                let sri = super::pb_q1(PBQ_REL_INFO, sub);
                if sri.u[0] == RELOPT_BASEREL {
                    let mut ba = SiftPbLeafArgs::default();
                    ba.u[0] = 0; // bms_add_member
                    ba.p[0] = base;
                    ba.i[0] = r as i64;
                    pb_op(PBO_BMS, &mut ba)?;
                    base = ba.p[0];
                }
            }
        }
    }
    Ok(base)
}

pub(crate) fn plan_shape_rs(
    root: *mut c_void,
    input_rel: *mut c_void,
    output_rel: *mut c_void,
) -> Result<bool, SiftError> {
    if !plan_query_ok_rs(root, output_rel)? {
        return Ok(false);
    }
    let iri = super::pb_q1(PBQ_REL_INFO, input_rel);
    let reloptkind = iri.u[0];
    let relid = iri.u[1];
    let lateral_relids = iri.p[2];
    let part_scheme = iri.p[6];
    if reloptkind != RELOPT_BASEREL && reloptkind != RELOPT_OTHER_MEMBER_REL {
        return Ok(false);
    }
    let ori = super::pb_q1(PBQ_REL_INFO, output_rel);
    if !lateral_relids.is_null() || ori.p[1].is_null() {
        return Ok(false);
    }
    let rta = super::pb_q_sub(PBQ_PLANNER_RT, root, relid);
    let rte = rta.p[0];
    let rti = super::pb_q1(PBQ_RTE_INFO, rte);
    let rtekind = rti.u[0];
    let relkind = rti.u[1];
    let inh = (rti.u[2] & (1 << 0)) != 0;
    let tablesample = rti.p[0];
    if rtekind != RTE_RELATION || !tablesample.is_null() {
        return Ok(false);
    }
    let ca = super::pb_op3(PBO_SIFT_PLAN_CALL, 3, root, input_rel, rte)?;
    let sec_ok = (ca.u[0] & 1) != 0;
    let rte_stored = (ca.u[0] & 2) != 0;
    if !sec_ok {
        return Ok(false);
    }
    Ok((rte_stored && !inh)
        || (relkind == RELKIND_PARTITIONED_TABLE && inh && !part_scheme.is_null()))
}

fn dependent_cols_walk(
    node: *mut c_void,
    keys: &mut *mut c_void,
    grouped: *mut c_void,
) -> Result<bool, SiftError> {
    if node.is_null() {
        return Ok(false);
    }
    let lm = super::pb_op2(PBO_PRED, 10, *keys, node)?;
    if lm.u[0] != 0 {
        return Ok(false);
    }
    let tag = node_tag(node);
    if tag == TAG_AGGREF || tag == TAG_GROUPINGFUNC || tag == TAG_WINDOWFUNC {
        return Ok(false);
    }
    let is_top_var = if tag == TAG_VAR {
        let vi = super::pb_q1(PBQ_VAR_INFO, node);
        vi.u[2] == 0 // varlevelsup == 0
    } else {
        false
    };
    let is_grouped_var = if !is_top_var {
        let gm = super::pb_op2(PBO_PRED, 10, grouped, node)?;
        if gm.u[0] != 0 {
            let cv = super::pb_op1(PBO_PRED, 1, node)?;
            cv.u[0] != 0
        } else {
            false
        }
    } else {
        false
    };
    if is_top_var || is_grouped_var {
        *keys = pg_lappend(*keys, node)?;
        return Ok(false);
    }
    pg_expr_walk(node, &mut |child| dependent_cols_walk(child, keys, grouped))
}

pub(crate) fn group_exprs_of_rs(root: *mut c_void) -> Result<*mut c_void, SiftError> {
    let pi = super::pb_q1(PBQ_PLANNER_INFO, root);
    let parse = pi.p[0];
    let proc_gc = pi.p[2];
    let upper_group_exprs = pi.p[5]; // upper_targets[UPPERREL_GROUP_AGG]->exprs or NULL
    let ql = super::pb_q1(PBQ_QUERY_LISTS, parse);
    let tlist = ql.p[0];
    let group_clause = ql.p[1];
    let grouping_sets = ql.p[2];

    let ex = super::pb_op2(PBO_EXPR_EXTRACT, 14, group_clause, tlist)?;
    let grouped = ex.p[0];

    let mut keys: *mut c_void = ptr::null_mut();
    let n = list_len(proc_gc);
    for i in 0..n {
        let sgc = list_nth(proc_gc, i);
        let ge = super::pb_op2(PBO_EXPR_EXTRACT, 15, sgc, tlist)?;
        keys = pg_lappend(keys, ge.p[0])?;
    }
    if !upper_group_exprs.is_null() && grouping_sets.is_null() {
        let _ = dependent_cols_walk(upper_group_exprs, &mut keys, grouped)?;
    }
    Ok(keys)
}

// ============================================================================
// 5. Scope Option Parser & Leg Memo
// ============================================================================

pub(crate) fn scope_parse_rs(
    text: *const c_char,
    err_out: *mut *const c_char,
) -> Result<*mut c_void, SiftError> {
    let mut eb = sift_abi::SiftErrBuf::zeroed();
    let mut parsed: *mut SiftRsScopeParsed = ptr::null_mut();
    // SAFETY: `text` is a valid C string from caller.
    let st = unsafe { sift_rs_scope_parse(text, &raw mut parsed, &raw mut eb) };
    if st != sift_abi::SiftStatus::Ok || parsed.is_null() {
        let msg = if eb.msg[0] != 0 {
            let len = (eb.msg_len as usize).min(eb.msg.len());
            core::str::from_utf8(&eb.msg[..len]).unwrap_or("invalid scope option")
        } else {
            "invalid scope option"
        };
        if !parsed.is_null() {
            // SAFETY: `parsed` was allocated by `sift_rs_scope_parse`.
            unsafe { sift_rs_scope_parsed_drop(parsed.cast()) };
        }
        let dup = pg_pstrdup(msg)?;
        if !err_out.is_null() {
            // SAFETY: caller provides writable `err_out`.
            unsafe { *err_out = dup };
        }
        return Ok(ptr::null_mut());
    }
    let res = materialize_scope_parsed(parsed);
    // SAFETY: always drop Rust handle even if PG allocation fails.
    unsafe { sift_rs_scope_parsed_drop(parsed.cast()) };
    res
}

fn materialize_scope_parsed(parsed: *mut SiftRsScopeParsed) -> Result<*mut c_void, SiftError> {
    let mut alloc_a = SiftPbLeafArgs::default();
    alloc_a.u[0] = 0; // alloc SiftScopeSpecs
    pb_op(PBO_SCOPE_MEMO_PG, &mut alloc_a)?;
    let all = alloc_a.p[0];

    // SAFETY: `parsed` is valid.
    let n = (unsafe { sift_rs_scope_parsed_len(parsed) } as usize).min(SIFT_SCOPE_MAX);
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
        // SAFETY: `parsed` and `&mut view` are valid.
        if !unsafe { sift_rs_scope_parsed_get(parsed, i as c_int, &raw mut view) } {
            break;
        }
        let mut cols_list: *mut c_void = ptr::null_mut();
        for c in 0..view.ncols {
            // SAFETY: `parsed` is valid.
            let col = unsafe { sift_rs_scope_parsed_col(parsed, i as c_int, c) };
            if !col.is_null() {
                let dup = pg_pstrdup_c(col)?;
                cols_list = pg_lappend(cols_list, dup.cast())?;
            }
        }
        let mat = super::pb_op3(
            PBO_SCOPE_MEMO_PG,
            1,
            all,
            (&raw const view).cast_mut().cast(),
            cols_list,
        )?;
    }
    Ok(all)
}

#[derive(Copy, Clone)]
struct SpecsMemoEntry {
    index_oid: u32,
    text: *mut c_char,
    specs: *mut c_void,
}

#[derive(Default)]
struct ScopeMemoState {
    specs_registered: bool,
    legs_registered: bool,
    specs_entries: [Option<SpecsMemoEntry>; 8],
}

thread_local! {
    static SCOPE_MEMO_STATE: RefCell<ScopeMemoState> = RefCell::new(ScopeMemoState::default());
}

pub(crate) fn scope_specs_rs(index: *mut c_void) -> Result<*mut c_void, SiftError> {
    let mut cnt = SiftPbLeafArgs::default();
    cnt.u[0] = 0; // SIFT_PLAN_COUNT(specs)
    pb_q(super::PBQ_PLAN_COUNT, &mut cnt);

    let rmeta = super::pb_q1(PBQ_REL_META, index);
    let relid = rmeta.u[0] as u32;
    let relam = rmeta.u[1] as u32;
    let has_rd_index = (rmeta.u[2] & 1) != 0;
    let indrelid = rmeta.u[3] as u32;
    let member_att = rmeta.i[0] as i16;

    let cat = super::pb_q0(PBQ_CATALOG_OIDS);
    let scope_am = cat.u[1] as u32;

    let text_ptr: *const c_char = if relam == scope_am {
        let pa = super::pb_op1(PBO_SCOPE_MEMO_PG, 2, index)?;
        let pairs = pa.p[0].cast::<c_char>();
        if pairs.is_null() || member_att <= 0 {
            return Ok(ptr::null_mut());
        }
        let attname = pg_cat_str(1, indrelid as u64, member_att as i64, ptr::null())?;
        let qid = pg_cat_str(6, 0, 0, attname.cast())?;
        let fa = super::pb_op2(PBO_SCOPE_MEMO_PG, 3, qid.cast(), pairs.cast())?;
        fa.p[0].cast()
    } else {
        let oa = super::pb_op1(PBO_SCOPE_MEMO_PG, if has_rd_index { 4 } else { 5 }, index)?;
        oa.p[0].cast()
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
    let mut lu = SiftPbLeafArgs::default();
    lu.u[0] = 6; // lookup specs_memo by (relid, text_ptr)
    lu.u[1] = relid as u64;
    lu.p[0] = text_ptr.cast_mut().cast();
    pb_op(PBO_SCOPE_MEMO_PG, &mut lu)?;
    if !lu.p[0].is_null() {
        return Ok(lu.p[0]);
    }

    let mut reg = SiftPbLeafArgs::default();
    reg.u[0] = 7; // register + create cx for specs_memo
    pb_op(PBO_SCOPE_MEMO_PG, &mut reg)?;
    let cx = reg.p[0];
    let old = pg_mcxt_switch(cx)?;
    let mut parse_err: *const c_char = ptr::null();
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
        let er = super::pb_op2(
            PBO_EREPORT,
            0,
            text_ptr.cast_mut().cast(),
            parse_err.cast_mut().cast(),
        )?;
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

    let mut pub_a = SiftPbLeafArgs::default();
    pub_a.u[0] = 8; // publish specs_memo slot
    pub_a.u[1] = relid as u64;
    pub_a.p[0] = cx;
    pub_a.p[1] = kept_text.cast();
    pub_a.p[2] = specs;
    pb_op(PBO_SCOPE_MEMO_PG, &mut pub_a)?;
    SCOPE_MEMO_STATE.with(|s| {
        let mut st = s.borrow_mut();
        st.specs_registered = true;
        let idx = (pub_a.u[0] as usize) & 7;
        st.specs_entries[idx] = Some(SpecsMemoEntry {
            index_oid: relid,
            text: kept_text,
            specs,
        });
    });
    Ok(specs)
}

pub(crate) fn scope_legs_rs(
    index: *mut c_void,
    scope: c_int,
    legs: *mut c_void,
) -> Result<c_int, SiftError> {
    let mut cnt = SiftPbLeafArgs::default();
    cnt.u[0] = 1; // SIFT_PLAN_COUNT(legs)
    pb_q(super::PBQ_PLAN_COUNT, &mut cnt);

    let rmeta = super::pb_q1(PBQ_REL_META, index);
    let relid = rmeta.u[0] as u32;

    let mut la = SiftPbLeafArgs::default();
    la.u[0] = 9; // legs_memo begin + lookup
    la.u[1] = relid as u64;
    la.i[0] = scope as i64;
    la.p[0] = legs;
    pb_op(PBO_SCOPE_MEMO_PG, &mut la)?;
    if la.u[0] != 0 {
        return Ok(la.i[0] as c_int);
    }
    let memo_gen = la.u[1];

    let mut fa = SiftPbLeafArgs::default();
    fa.u[0] = 10; // memset(legs) + sift_scope_legs_find + check valid
    fa.u[1] = memo_gen;
    fa.i[0] = scope as i64;
    fa.p[0] = index;
    fa.p[1] = legs;
    pb_op(PBO_SCOPE_MEMO_PG, &mut fa)?;
    let n = fa.i[0] as c_int;
    if fa.u[0] == 0 {
        return Ok(n);
    }

    let mut pa = SiftPbLeafArgs::default();
    pa.u[0] = 11; // register + create cx + legs_copy + publish
    pa.u[1] = relid as u64;
    pa.u[2] = memo_gen;
    pa.i[0] = scope as i64;
    pa.i[1] = n as i64;
    pa.p[0] = legs;
    pb_op(PBO_SCOPE_MEMO_PG, &mut pa)?;
    SCOPE_MEMO_STATE.with(|s| {
        s.borrow_mut().legs_registered = true;
    });
    Ok(n)
}

pub(crate) fn dispatch(op: u32, a: &mut SiftPbLeafArgs) -> Result<(), SiftError> {
    match op {
        PB_CALL_CARD_ESTIMATE => card_estimate_rs(a.p[0].cast(), a.p[1].cast(), a.p[2].cast()),
        PB_CALL_FREG_CREATE => super::set_p(a, freg_create_rs(a.p[0])),
        PB_CALL_PLAN_QUERY_OK => super::set_b(a, plan_query_ok_rs(a.p[0], a.p[1])),
        PB_CALL_PLAN_FACT_OK => super::set_b(a, plan_fact_ok_rs(a.p[0], a.p[1])),
        PB_CALL_PLAN_BASE_RELIDS => super::set_p(a, plan_base_relids_rs(a.p[0], a.p[1])),
        PB_CALL_PLAN_SHAPE => super::set_b(a, plan_shape_rs(a.p[0], a.p[1], a.p[2])),
        PB_CALL_GROUP_EXPRS_OF => super::set_p(a, group_exprs_of_rs(a.p[0])),
        PB_CALL_SCOPE_PARSE => super::set_p(a, scope_parse_rs(a.p[0].cast(), a.p[1].cast())),
        PB_CALL_SCOPE_SPECS => super::set_p(a, scope_specs_rs(a.p[0])),
        PB_CALL_SCOPE_LEGS => super::set_i(
            a,
            scope_legs_rs(a.p[0], a.i[0] as c_int, a.p[1]).map(i64::from),
        ),
        _ => Err(SiftError::InvalidParam {
            msg: format!("unknown core_bridge op {op}"),
        }),
    }
}
