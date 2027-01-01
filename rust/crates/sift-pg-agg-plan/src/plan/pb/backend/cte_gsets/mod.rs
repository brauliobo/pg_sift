use crate::plan::cte::fields::CteRead;
use crate::plan::host::scope::run::CteCopies;
use crate::plan::ir::emit::CCteWalk;
use sift_abi::{PgNode, SiftErrBuf, SiftStatus};
use sift_pg_base::pg::borrow::PgRef;
use sift_pg_sys::pg as sys;

#[cfg(feature = "host-pg")]
pub mod cte_dependencies;
#[cfg(feature = "host-pg")]
pub mod gsets;
use super::bridge;
use crate::guard;
use crate::hooks::{sift_derived_predicate_ok, sift_is_score_expr, sift_stats_index_advice, store_ops_for_oid};
use crate::ile::keys_src::{plan_bind_impl, sift_agg_source_close, sift_agg_source_open};
use crate::ile::periodic_text::text_branches;
use crate::ile::safety::agg_aggref_raises;
use crate::plan::cte::exports::{
    sift_cte_collect_deferred_fences, sift_cte_hit_deferred_fences, sift_cte_hoist_in_body_and_deps,
    sift_cte_needs_materialization, sift_cte_restore_deferred_fences, sift_cte_scope_key, sift_cte_tag_deferred_fences,
    sift_cte_tag_join_inputs, sift_cte_tuplestore_cost, sift_cte_wrap_deferred_fences, sift_cte_wrap_rte_offset_zero,
};
use crate::plan::cte::scan;
use crate::plan::host::client::list_node;
use crate::plan::host::client::{arr_rw, list_length, node_tags, struct_size};
use crate::plan::host::externs::deparse_expression;
use crate::plan::host::fields::*;
use crate::plan::host::{inspect, pg, snapshot};
use crate::plan::scope::col_keys::sift_scope_word_type;
use crate::plan::scope::keymap::sift_keymap_column_refusal;
use crate::plan::scope::route_plan::scope_planned;
use crate::plan::tail::key_push::sift_agg_union_buckets_rewrite;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_host::SiftError;
use sift_pg_base::host_result;
unsafe extern "C" {
    fn sift_ap_planner_hook(
        parse: *mut sys::Query,
        sql: *const core::ffi::c_char,
        cursor_options: c_int,
        params: sys::ParamListInfo,
        out: &mut *mut sys::PlannedStmt,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_ap_cte_mark_scannable(
        query: *mut sys::Query,
        walk: *mut crate::plan::ir::emit::CCteWalk,
        out: &mut *mut sys::List,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn deparse_context_for(alias: *const core::ffi::c_char, relid: u32) -> *mut c_void;
}
#[derive(Debug)]
pub struct AdviceCtx {
    natts: i64,
    indkeys: *mut PgNode,
    remap: bool,
    valid: bool,
}
pub unsafe extern "C" fn advice_qual_mut(
    n: *mut c_void,
    ctx: *mut c_void,
    st: *mut SiftStatus,
    err: *mut SiftErrBuf,
) -> *mut c_void {
    unsafe {
        if n.is_null() {
            return ptr::null_mut();
        }
        let mut out = n;
        let rc = guard::run_ffi(err, || {
            let q = &mut *ctx.cast::<AdviceCtx>();
            let tg = node_tags(n.cast_const().cast(), false).1;
            if tg == 6 {
                let v = pg::ast_copy(n.cast())?;
                let var = crate::pg::required_node::<sys::Var>(&v)?;
                let lvl = var.varlevelsup();
                let mut att_i = i64::from(var.varattno());
                if lvl != 0 || att_i <= 0 || (q.remap && att_i > q.natts) {
                    q.valid = false;
                } else if q.remap && !q.indkeys.is_null() {
                    att_i = arr_rw(q.indkeys, 2, (att_i - 1) as u64, false, 1) as i64;
                    (*var.as_ptr()).varattno = att_i as i16;
                }
                q.valid &= att_i > 0;
                (*var.as_ptr()).varno = 1;
                (*var.as_ptr()).varnosyn = 1;
                (*var.as_ptr()).varattnosyn = att_i as i16;
                out = v.cast();
                return Ok(());
            }
            if tg == 8 || tg == 27 {
                q.valid = false;
            }
            out = (pg::mutate_expr(n.cast(), advice_qual_mut, ctx.cast())?).cast();
            Ok(())
        });
        if rc != SiftStatus::Ok {
            *st = rc;
        }
        out
    }
}
pub fn members_flags(p: Option<PgRef<'_, PgNode>>, ok: bool) -> Result<u64, SiftError> {
    let plan = unsafe { &*p.as_ptr().cast::<crate::plan::abi::rewrite::CAggPlan>() };
    let sp = &plan.spec;
    let jb_fl = bridge::tail::json_flags(crate::plan::host::invoke::live!(
        plan.ops.cast::<sift_pg_agg_exec::abi::win_topn::CSiftStoreOps>()
    ));
    let (pc, ic, ev) = ((jb_fl & 1) != 0, (jb_fl & 2) != 0, (jb_fl & 4) != 0);
    let (mut mp, mut rz) = (false, false);
    for m in crate::plan::host::client::list_ptrs(sp.jmembers.cast()) {
        let ty = inspect::integer_value(list_node(m.cast(), 2).cast());
        let len = list_length(m.cast()) as i64;
        let last = list_node(m.cast(), len - 1).cast();
        let bc = ty == 16 && node_tags(last, false).1 == 7;
        mp |= !pc && !bc;
        rz |= ty != 25 && !bc;
    }
    Ok(1 | (u64::from(ok) << 1)
        | (u64::from(mp) << 2)
        | (u64::from(ic) << 3)
        | (u64::from(ev) << 4)
        | (u64::from(rz) << 5)
        | (u64::from(!sp.vqual.is_null() || sp.nfilters > 0 || !sp.ext.is_null() || !plan.text.is_null()) << 6))
}
fn any_plan(
    statement: Option<PgRef<'_, PgNode>>,
    predicate: impl Fn(PgRef<'_, sys::Node>) -> bool,
) -> Result<bool, SiftError> {
    use crate::plan::cte::tree::{PlanWalkAct, stmt_walk};
    let Some(stmt) = statement else { return Ok(false) };
    stmt_walk(stmt, &mut |plan, _| {
        sift_pg_base::pg::error::check_interrupts()?;
        Ok(if crate::pg::tagged(Some(plan)).is_some_and(&predicate) {
            PlanWalkAct::Stop
        } else {
            PlanWalkAct::Continue
        })
    })
}
pub(crate) fn walk_statement(statement: Option<PgRef<'_, PgNode>>) -> Result<bool, SiftError> {
    any_plan(statement, |p| {
        p.tag() == sys::NodeTag::T_CustomScan && crate::plan::pb::misc_plan::is_agg_scan_excl_join_filter_rs(Some(p))
    })
}
pub(crate) fn statement_flags(p: Option<PgRef<'_, PgNode>>) -> Result<u64, SiftError> {
    let b0 = u64::from(walk_statement(p)?);
    let b1 = u64::from(any_plan(p, |n| {
        n.tag() == sys::NodeTag::T_CustomScan && crate::plan::pb::misc_plan::is_agg_family_scan_rs(Some(n))
    })?);
    let b2 = u64::from(crate::plan::fields::typed(p).map_or(Ok(false), scope_planned)?);
    let b3 = u64::from(any_plan(p, |n| {
        matches!(n.tag(), sys::NodeTag::T_Append | sys::NodeTag::T_MergeAppend)
            && n.cast::<sys::Plan>().is_some_and(|v| v.parallel_aware())
    })?);
    Ok(b0 | (b1 << 1) | (b2 << 2) | (b3 << 3))
}
pub(crate) fn copy_reader<'a>(
    pp: crate::plan::pb::cte::PlannerParams<'a>,
) -> Result<Option<PgRef<'a, PgNode>>, SiftError> {
    let parse = pp.parse.map_or(ptr::null_mut(), PgRef::as_ptr);
    let sql = pp.query_string.map_or(ptr::null(), |s| s.as_ptr());
    let params = pp.bound_params.map_or(ptr::null_mut(), PgRef::as_ptr);
    let mut plan = ptr::null_mut();
    // SAFETY: the planner hook gave the query, its text and its parameters.
    unsafe {
        host_result!(sift_ap_planner_hook(parse.cast(), sql, pp.cursor_options as c_int, params.cast(), &mut plan,))
    }?;
    // SAFETY: `plan` is null or a live `PlannedStmt`.
    Ok(unsafe { PgRef::from_raw(plan.cast()) })
}
pub(crate) fn move_readers(query: Option<PgRef<'_, PgNode>>) -> Result<(), SiftError> {
    sift_plan_ir::cte::scan_driver::run_move_readers(&mut crate::plan::bridge::pg_ast::PgCteHost::default(), query)
}
pub(crate) fn init_walk<'a>(
    query: Option<PgRef<'a, PgNode>>,
    w: Option<PgRef<'a, PgNode>>,
    scope_only: bool,
) -> Result<sift_pg_base::pg::borrow::PgListRef<'a, sift_pg_sys::pg::Node>, SiftError> {
    let state = unsafe { &mut *w.as_ptr().cast::<CCteWalk>() };
    state.top = query.as_ptr();
    state.scope_only = scope_only;
    state.proof_cx = ptr::null_mut();
    state.folded_cache = ptr::null_mut();
    if state.union_collapsed && !state.keep_materialized.is_null() {
        pg::free_list(state.keep_materialized)?;
        state.keep_materialized = crate::plan::cte::exports::prepare_filters_impl(query, false)?;
    }
    let mut out = ptr::null_mut();
    // SAFETY: the walk was just set up for the query.
    unsafe { host_result!(sift_ap_cte_mark_scannable(query.as_ptr().cast(), state, &mut out)) }?;
    // SAFETY: `out` is NIL or a live PG `List` of `Query` nodes.
    Ok(unsafe { sift_pg_base::pg::borrow::PgListRef::from_raw(out) })
}
pub(crate) struct ReadCteResult<'a> {
    pub(crate) bc: Vec<i32>,
    pub(crate) be: Vec<i32>,
    pub(crate) body: Option<PgRef<'a, sift_pg_sys::pg::Query>>,
    pub(crate) copies: i32,
}
pub(crate) fn read_cte<'a>(
    cte: Option<PgRef<'a, PgNode>>,
    rd: Option<PgRef<'a, PgNode>>,
    wk: Option<PgRef<'a, PgNode>>,
) -> Result<Option<ReadCteResult<'a>>, SiftError> {
    let state = unsafe { &*wk.as_ptr().cast::<CCteWalk>() };
    let read = unsafe { &mut *rd.as_ptr().cast::<CteRead>() };
    let top = unsafe { PgRef::from_raw(state.top) };
    if crate::plan::host::client::contains_ptr(state.keep_materialized.cast(), cte.as_ptr()) != 0 {
        return Ok(None);
    }
    let keep = if let Some(top) = top {
        sift_plan_ir::cte::policy_driver::run_keep_shared_non_scope_dim(
            &mut crate::plan::bridge::query_tree::PlannerTree::default(),
            cte.ok_or_else(|| SiftError::invalid("missing CTE"))?,
            top,
            state.scope_only,
            read.raises,
            read.raises_below,
        )?
    } else {
        false
    };
    let common = crate::plan::fields::required::<sys::CommonTableExpr>(cte)?;
    if keep {
        crate::plan::fields::write_fields!(common, ctematerialized = sys::CTEMaterialize::CTEMaterializeAlways);
        read.inlined = false;
        return Ok(None);
    }
    let copies = read.copies;
    let (bc, be) = crate::plan::host::client::list_ptrs(read.body_copies)
        .map(|e| {
            let entry = unsafe { &*e.cast::<CteCopies>() };
            let source = unsafe { &*entry.read.cast::<CteRead>() };
            (entry.copies, source.expanded_copies)
        })
        .unzip();
    let body = common.ctequery().and_then(PgRef::cast);
    Ok(Some(ReadCteResult { bc, be, body, copies }))
}
pub(crate) fn inline_cte(
    q: Option<PgRef<'_, PgNode>>,
    cte: Option<PgRef<'_, PgNode>>,
    rd: Option<PgRef<'_, PgNode>>,
    wk: Option<PgRef<'_, PgNode>>,
    mc: i64,
    pagg: bool,
    er: bool,
) -> Result<bool, SiftError> {
    let common = crate::plan::fields::required::<sys::CommonTableExpr>(cte)?;
    let b_r = crate::pg::opt_abi(common.ctequery());
    let body = b_r.as_ptr();
    let query = crate::plan::fields::typed::<sys::Query>(b_r);
    let wk = wk.as_ptr();
    let state = unsafe { &*wk.cast::<CCteWalk>() };
    let read = unsafe { &mut *rd.as_ptr().cast::<CteRead>() };
    let d_r = unsafe { PgRef::from_raw(read.deps) };
    let t_r = unsafe { PgRef::from_raw(state.top) };
    let sq_r = unsafe { PgRef::from_raw(state.safe_queries) };
    let rec = common.cterecursive();
    let materialization = common.ctematerialized();
    let rcnt_i = i64::from(common.cterefcount());
    let b_so = crate::pg::opt_abi(query.and_then(|q| q.set_operations()));
    let scope_only = state.scope_only;
    let collapsed = state.union_collapsed;
    let has_origins = !state.join_origins.is_null();
    let share = state.share_lateral;
    let eligible = state.lateral_share_eligible;
    let (mut bar, mut fences, mut deferred, mut es) = (None, None, None, None);
    let (mut sh, mut sk, mut le, mut ns) = (false, false, false, false);
    let mut copies = 0;
    let mut full_join_order = false;

    if !scope_only
        && !rec
        && materialization != sys::CTEMaterialize(2)
        && (rcnt_i > 1 || materialization == sys::CTEMaterialize::CTEMaterializeAlways)
        && !(rcnt_i > 1 && pagg)
        && query.is_some_and(|q| q.command_type() == sys::CmdType::CMD_SELECT && q.row_marks().is_empty())
        && !sift_cte_needs_materialization(b_r, d_r, rcnt_i > 1)?
        && (read.scannable || read.mat_agg_producer)
        && rcnt_i <= mc
    {
        let _oc = scan::enter_proof_cx_rs(wk)?;
        let g0 = snapshot::planner_settings();
        let scope_on = (g0.flags & (1 << 2)) != 0;
        let prep_res = if !(scope_on
            && sift_plan_ir::cte::scope_driver::run_cte_dimension_candidate(
                &mut crate::plan::bridge::pg_ast::PgCteHost::default(),
                cte,
                t_r,
            )? != 0)
        {
            sift_plan_ir::cte::hoist_driver::run_prepare_safe_queries(
                &mut crate::plan::bridge::pg_ast::PgCteHost::default(),
                t_r,
                q,
                b_r,
                d_r,
                read.raises_below,
                sq_r,
            )?
        } else {
            None
        };
        if let Some((es_new, fwr)) = prep_res {
            es = es_new;
            let ub = collapsed
                || (b_so.is_some()
                    && sift_plan_ir::cte::read_eval_driver::run_cte_union_all(
                        &mut crate::plan::bridge::pg_ast::PgCteHost::default(),
                        b_so,
                    )?);
            let res = crate::plan::cte::read::run_cte_readers_raise_alike_rs(
                t_r,
                q,
                cte,
                unsafe { PgRef::from_raw((*wk.cast::<CCteWalk>()).folded_cache) },
                if ub { 2 } else { 1 },
                mc as i32,
                es,
                fwr,
                has_origins,
                true,
                true,
                true,
            )?;
            sh = res.ok;
            if sh {
                copies = res.copies;
                ns = res.serial_append;
                full_join_order = has_origins && res.full_join_order;
                fences = res.fence_rtes;
                deferred = res.deferred_fence_rtes;
            }
            if res.keep_mat {
                bar = res.mat_barriers;
            }
        }
        drop(_oc);
        let _ = pg::free_list(es.as_ptr().cast())?;
    }
    if !sh && !read.scannable {
        let _oc = scan::enter_proof_cx_rs(wk)?;
        let fc_r = unsafe { PgRef::from_raw((*wk.cast::<CCteWalk>()).folded_cache) };

        sk = sift_cte_scope_key(cte, q, t_r, sq_r, fc_r)?;
    }
    let mat = !scope_only
        && !sh
        && !sk
        && !rec
        && materialization == sys::CTEMaterialize(2)
        && rcnt_i > 1
        && pagg
        && (read.scannable || read.mat_agg_producer)
        && !read.raises
        && !read.raises_below
        && pg::ast_volatile(body)? == 0;
    if !scope_only && !sh && !sk && !mat && (share || !eligible) {
        let _oc = scan::enter_proof_cx_rs(wk)?;
        le = sift_plan_ir::cte::scan_driver::run_lateral_share_eligible(
            &mut crate::plan::bridge::pg_ast::PgCteHost::default(),
            cte,
            q,
            t_r,
            read.raises,
            read.raises_below,
        )?;
    }
    let mut rf = false;
    let state = unsafe { &mut *wk.cast::<CCteWalk>() };
    state.full_join_order_needed |= full_join_order;
    state.serial_append_needed |= sh && ns;
    state.lateral_share_eligible |= le;
    if sh || sk {
        state.found += 1;
        state.scope_keys += i32::from(sk);
        crate::plan::fields::write_fields!(common, ctematerialized = sys::CTEMaterialize(2));
        if sh {
            state.safe_queries = pg::append(state.safe_queries, body)?;
            state.keep_materialized = pg::concat_unique(state.keep_materialized, bar.as_ptr().cast())?;
            state.fence_rtes = pg::concat_unique(state.fence_rtes, fences.as_ptr().cast())?;
            state.deferred_fence_rtes = pg::concat_unique(state.deferred_fence_rtes, deferred.as_ptr().cast())?;
            state.hoist_reads = pg::append(state.hoist_reads, rd.as_ptr())?;
        }
    } else if mat || (share && le) {
        if mat {
            state.materialized_agg = true;
        } else {
            state.shared_lateral_names = pg::append(state.shared_lateral_names, common.ctename().node_opt().as_ptr())?;
            state.materialized_lateral = true;
        }
        state.found += 1;
        crate::plan::fields::write_fields!(common, ctematerialized = sys::CTEMaterialize::CTEMaterializeAlways);
    } else {
        rf = er
            && !scope_only
            && read.scannable
            && !sift_plan_ir::cte::read_eval_driver::run_cte_inlined(
                &mut crate::plan::bridge::pg_ast::PgCteHost::default(),
                cte,
            )?
            && rcnt_i > 1
            && query.is_none_or(|q| {
                !q.has_aggs()
                    && q.group_clause().is_empty()
                    && q.grouping_sets().is_empty()
                    && q.having_qual().is_none()
            });
    }
    read.inlined = sift_plan_ir::cte::read_eval_driver::run_cte_inlined(
        &mut crate::plan::bridge::pg_ast::PgCteHost::default(),
        cte,
    )?;
    if sh && read.inlined {
        read.expanded_copies = copies;
        if copies > 1 {
            for e in crate::plan::host::client::list_ptrs(read.body_copies) {
                let entry = unsafe { &*e.cast::<CteCopies>() };
                let source = unsafe { &mut *entry.read.cast::<CteRead>() };
                source.expanded_copies += (copies - 1) * entry.copies;
            }
        }
    }
    let _ = pg::free_list(bar.as_ptr().cast())?;
    let _ = pg::free_list(fences.as_ptr().cast())?;
    let _ = pg::free_list(deferred.as_ptr().cast())?;
    Ok(rf)
}

use crate::plan::fields::Child;
use sift_pg_base::pg::borrow::PgRefOpt;
