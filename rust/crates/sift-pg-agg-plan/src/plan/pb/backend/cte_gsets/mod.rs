use sift_pg_base::pg::borrow::PgRef;
use sift_pg_base::pg::pg_try_call;
#[cfg(feature = "host-pg")]
pub mod cte_dependencies;
#[cfg(feature = "host-pg")]
pub mod gsets;
use super::{bridge, op_d, pb_cb};
use crate::guard;
use crate::hooks::{sift_derived_predicate_ok, sift_is_score_expr, sift_stats_index_advice, store_ops_for_oid};
use crate::ile::keys_src::{sift_agg_plan_bind, sift_agg_source_close, sift_agg_source_open};
use crate::ile::periodic_text::text_match_impl;
use crate::ile::safety::agg_aggref_raises;
use crate::plan::bridge::ast_helpers;
use crate::plan::cte::exports::{
    sift_cte_collect_deferred_fences, sift_cte_hit_deferred_fences, sift_cte_hoist_in_body_and_deps,
    sift_cte_needs_materialization, sift_cte_prepare_safe_queries, sift_cte_readers_raise_alike,
    sift_cte_restore_deferred_fences, sift_cte_scope_key, sift_cte_tag_deferred_fences, sift_cte_tag_join_inputs,
    sift_cte_tuplestore_cost, sift_cte_wrap_deferred_fences, sift_cte_wrap_rte_offset_zero,
};
use crate::plan::cte::scan;
use crate::plan::host::client::{arr_rw, fd_addr, fd_get, fd_set, fd_set_batch, list_length, node_tags, struct_size};
use crate::plan::host::client::{fd_ptr, fd_set_ptr, field_pointer, list_node};
use crate::plan::host::externs::deparse_expression;
use crate::plan::host::fields::*;
use crate::plan::host::inlines::set_pointers;
use crate::plan::host::snapshot;
use crate::plan::host::{inspect, pg};
use crate::plan::scope::col_keys::sift_scope_word_type;
use crate::plan::scope::keymap::sift_keymap_column_refusal;
use crate::plan::scope::route_plan::scope_planned;
use crate::plan::tail::key_push::sift_agg_union_buckets_rewrite;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;
unsafe extern "C" {
    pub fn deparse_context_for(alias: *const core::ffi::c_char, relid: u32) -> *mut c_void;
}
#[derive(Debug)]
pub struct AdviceCtx {
    natts: i64,
    indkeys: *mut sift_abi::PgNode,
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
                let lvl = fd_get(v, FD_VAR_VARLEVELSUP);
                let mut att = fd_get(v, FD_VAR_VARATTNO);
                let mut att_i = att as i64;
                if lvl != 0 || att_i <= 0 || (q.remap && att_i > q.natts) {
                    q.valid = false;
                } else if q.remap && !q.indkeys.is_null() {
                    att_i = arr_rw(q.indkeys, 2, (att_i - 1) as u64, false, 1) as i64;
                    att = att_i as u64;
                    fd_set(v, FD_VAR_VARATTNO, att);
                }
                q.valid &= att_i > 0;
                fd_set(v, FD_VAR_VARNO, 1);
                fd_set(v, FD_VAR_VARNOSYN, 1);
                fd_set(v, FD_VAR_VARATTNOSYN, att);
                out = v.cast();
                return Ok(());
            }
            if tg == 8 || tg == 27 {
                q.valid = false;
            }
            out = (pg::mutate_expr(n.cast(), advice_qual_mut as *mut sift_abi::PgNode, ctx.cast())?).cast();
            Ok(())
        });
        if rc != SiftStatus::Ok {
            *st = rc;
        }
        out
    }
}
pub fn members_flags(
    p: Option<sift_pg_base::pg::borrow::PgRef<'_, sift_abi::PgNode>>,
    ok: bool,
) -> Result<u64, SiftError> {
    let p = p.map_or(ptr::null_mut(), sift_pg_base::pg::borrow::PgRef::as_ptr);
    let sp = fd_addr(p, FD_AGGPLAN_SPEC);
    let jm = fd_ptr(sp, FD_SIFTAGGSPEC_JMEMBERS);
    let vq = fd_ptr(sp, FD_SIFTAGGSPEC_VQUAL);
    let nf = fd_get(sp, FD_SIFTAGGSPEC_NFILTERS);
    let ext = fd_ptr(sp, FD_SIFTAGGSPEC_EXT);
    let ops = fd_ptr(p, FD_AGGPLAN_OPS);
    let txt = fd_ptr(p, FD_AGGPLAN_TEXT);
    let jb_fl = bridge::tail::json_flags(ops)?;
    let (pc, ic, ev) = ((jb_fl & 1) != 0, (jb_fl & 2) != 0, (jb_fl & 4) != 0);
    let (mut mp, mut rz) = (false, false);
    for m in crate::plan::host::client::list_ptrs(jm) {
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
        | (u64::from(!vq.is_null() || (nf as i64) > 0 || !ext.is_null() || !txt.is_null()) << 6))
}
pub(crate) fn walk_statement(
    statement: Option<sift_pg_base::pg::borrow::PgRef<'_, sift_abi::PgNode>>,
) -> Result<bool, SiftError> {
    ast_helpers::stmt_walk_impl(
        statement.map_or(ptr::null_mut(), sift_pg_base::pg::borrow::PgRef::as_ptr),
        pb_cb(13),
        0,
        true,
    )
}
pub(crate) fn statement_flags(
    p: Option<sift_pg_base::pg::borrow::PgRef<'_, sift_abi::PgNode>>,
) -> Result<u64, SiftError> {
    let p = p.map_or(ptr::null_mut(), sift_pg_base::pg::borrow::PgRef::as_ptr);
    let b0 = u64::from(ast_helpers::stmt_walk_impl(p, pb_cb(13), 0, true)?);
    let b1 = u64::from(ast_helpers::stmt_walk_impl(p, pb_cb(13), 1, true)?);
    // SAFETY: the caller gives a complete planned statement.
    let b2 = u64::from(unsafe { PgRef::from_raw(p.cast()) }.map_or(Ok(false), scope_planned)?);
    let b3 = u64::from(ast_helpers::stmt_walk_impl(p, pb_cb(14), 0, true)?);
    Ok(b0 | (b1 << 1) | (b2 << 2) | (b3 << 3))
}
pub(crate) fn copy_reader<'a>(
    pp: crate::plan::pb::cte::PlannerParams<'a>,
) -> Result<Option<sift_pg_base::pg::borrow::PgRef<'a, sift_abi::PgNode>>, SiftError> {
    let mut ap = crate::plan::host::operations::ApPlanHooks::default();
    ap.set_p_slice(
        0,
        &[
            pp.parse.map_or(ptr::null_mut(), sift_pg_base::pg::borrow::PgRef::as_ptr),
            pp.query_string.map_or(ptr::null_mut(), |s| s.as_ptr().cast_mut().cast()),
            pp.bound_params.map_or(ptr::null_mut(), sift_pg_base::pg::borrow::PgRef::as_ptr),
        ],
    );
    ap.kind = pp.cursor_options as i64;
    let out = op_d(3, 0, ap)?.query.cast();
    // SAFETY: `out` is null or a live `PlannedStmt` returned by the planner hook.
    Ok(unsafe { sift_pg_base::pg::borrow::PgRef::from_raw(out) })
}
pub(crate) fn move_readers(
    query: Option<sift_pg_base::pg::borrow::PgRef<'_, sift_abi::PgNode>>,
) -> Result<(), SiftError> {
    let query = query.map_or(ptr::null_mut(), sift_pg_base::pg::borrow::PgRef::as_ptr);
    sift_plan_ir::cte::scan_driver::run_move_readers(
        &mut crate::plan::bridge::pg_ast::PgCteHost,
        crate::plan::bridge::pg_ast::from_ptr(query.cast()),
    )
}
pub(crate) fn named_context<'a>(
    parent: Option<sift_pg_base::pg::borrow::PgRef<'a, sift_abi::HostMemCtx>>,
    name: &str,
) -> Result<Option<sift_pg_base::pg::borrow::PgRef<'a, sift_abi::HostMemCtx>>, SiftError> {
    let nm = pg::duplicate_n(name.as_ptr().cast(), name.len() as u64)?;
    let cx =
        pg::create_context(parent.map_or(ptr::null_mut(), sift_pg_base::pg::borrow::PgRef::as_ptr).cast(), nm)?.cast();
    // SAFETY: `cx` is a newly created live PostgreSQL memory context.
    Ok(unsafe { sift_pg_base::pg::borrow::PgRef::from_raw(cx) })
}
pub(crate) fn init_walk<'a>(
    query: Option<sift_pg_base::pg::borrow::PgRef<'a, sift_abi::PgNode>>,
    w: Option<sift_pg_base::pg::borrow::PgRef<'a, sift_abi::PgNode>>,
    scope_only: bool,
) -> Result<sift_pg_base::pg::borrow::PgListRef<'a, sift_pg_sys::pg::Node>, SiftError> {
    let (query_p, w_p) = (
        query.map_or(ptr::null_mut(), sift_pg_base::pg::borrow::PgRef::as_ptr),
        w.map_or(ptr::null_mut(), sift_pg_base::pg::borrow::PgRef::as_ptr),
    );
    fd_set_ptr(w_p, FD_CTEWALK_TOP, query_p);
    fd_set(w_p, FD_CTEWALK_SCOPE_ONLY, u64::from(scope_only));
    fd_set_ptr(w_p, FD_CTEWALK_PROOF_CX, ptr::null_mut::<sift_abi::PgNode>());
    fd_set_ptr(w_p, FD_CTEWALK_FOLDED_CACHE, ptr::null_mut::<sift_abi::PgNode>());
    let uc = fd_get(w_p, FD_CTEWALK_UNION_COLLAPSED);
    let km = fd_ptr(w_p, FD_CTEWALK_KEEP_MATERIALIZED);
    if uc != 0 && !km.is_null() {
        let _ = pg::free_list(km)?;
        let nkm = crate::plan::cte::exports::prepare_filters_impl(query, false)?;
        fd_set_ptr(w_p, FD_CTEWALK_KEEP_MATERIALIZED, nkm);
    }
    let ap =
        crate::plan::host::operations::ApPlanHooks { query: query_p.cast(), sql: w_p.cast(), ..Default::default() };
    let out = op_d(3, 1, ap)?.query.cast();
    // SAFETY: `out` is NIL or a live PG `List` of `Query` nodes.
    Ok(unsafe { sift_pg_base::pg::borrow::PgListRef::from_raw(out) })
}
pub(crate) struct ReadCteResult<'a> {
    pub(crate) bc: Vec<i32>,
    pub(crate) be: Vec<i32>,
    pub(crate) body: Option<sift_pg_base::pg::borrow::PgRef<'a, sift_pg_sys::pg::Query>>,
    pub(crate) copies: i32,
}
pub(crate) fn read_cte<'a>(
    cte: Option<sift_pg_base::pg::borrow::PgRef<'a, sift_abi::PgNode>>,
    rd: Option<sift_pg_base::pg::borrow::PgRef<'a, sift_abi::PgNode>>,
    wk: Option<sift_pg_base::pg::borrow::PgRef<'a, sift_abi::PgNode>>,
) -> Result<Option<ReadCteResult<'a>>, SiftError> {
    let (cte, rd, wk) = (
        cte.map_or(ptr::null_mut(), sift_pg_base::pg::borrow::PgRef::as_ptr),
        rd.map_or(ptr::null_mut(), sift_pg_base::pg::borrow::PgRef::as_ptr),
        wk.map_or(ptr::null_mut(), sift_pg_base::pg::borrow::PgRef::as_ptr),
    );
    if crate::plan::host::client::contains_ptr(field_pointer(wk, FD_CTEWALK_KEEP_MATERIALIZED).cast(), cte) != 0 {
        return Ok(None);
    }
    let keep = unsafe {
        crate::plan::bridge::query_tree::with_query(fd_ptr(wk, FD_CTEWALK_TOP), |tree, top| {
            let Some(top) = top else { return Ok(false) };
            let cte =
                sift_pg_base::pg::borrow::PgRef::from_raw(cte).ok_or_else(|| SiftError::invalid("missing CTE"))?;
            sift_plan_ir::cte::policy_driver::run_keep_shared_non_scope_dim(
                tree,
                cte,
                top,
                fd_get(wk, FD_CTEWALK_SCOPE_ONLY) != 0,
                fd_get(rd, FD_CTEREAD_RAISES) != 0,
                fd_get(rd, FD_CTEREAD_RAISES_BELOW) != 0,
            )
        })?
    };
    if keep {
        fd_set(cte, FD_COMMONTABLEEXPR_CTEMATERIALIZED, 1); // CTEMaterializeAlways
        fd_set(rd, FD_CTEREAD_INLINED, 0);
        return Ok(None);
    }
    let bcs = fd_ptr(rd, FD_CTEREAD_BODY_COPIES);
    let copies = fd_get(rd, FD_CTEREAD_COPIES) as i32;
    let n = list_length(bcs.cast()) as usize;
    let mut bc = Vec::with_capacity(n);
    let mut be = Vec::with_capacity(n);
    for e in crate::plan::host::client::list_ptrs(bcs) {
        let ec = fd_get(e, FD_CTECOPIES_COPIES) as i32;
        let er = fd_ptr(e, FD_CTECOPIES_READ);
        let ex = fd_get(er, FD_CTEREAD_EXPANDED_COPIES) as i32;
        bc.push(ec);
        be.push(ex);
    }
    // SAFETY: `FD_COMMONTABLEEXPR_CTEQUERY` is null or a live `Query`.
    let body =
        unsafe { sift_pg_base::pg::borrow::PgRef::from_raw(field_pointer(cte, FD_COMMONTABLEEXPR_CTEQUERY).cast()) };
    Ok(Some(ReadCteResult { bc, be, body, copies }))
}
pub(crate) fn inline_cte(
    q: Option<sift_pg_base::pg::borrow::PgRef<'_, sift_abi::PgNode>>,
    cte: Option<sift_pg_base::pg::borrow::PgRef<'_, sift_abi::PgNode>>,
    rd: Option<sift_pg_base::pg::borrow::PgRef<'_, sift_abi::PgNode>>,
    wk: Option<sift_pg_base::pg::borrow::PgRef<'_, sift_abi::PgNode>>,
    mc: i64,
    pagg: bool,
    er: bool,
) -> Result<bool, SiftError> {
    let (q, cte, rd, wk) = (
        q.map_or(ptr::null_mut(), sift_pg_base::pg::borrow::PgRef::as_ptr),
        cte.map_or(ptr::null_mut(), sift_pg_base::pg::borrow::PgRef::as_ptr),
        rd.map_or(ptr::null_mut(), sift_pg_base::pg::borrow::PgRef::as_ptr),
        wk.map_or(ptr::null_mut(), sift_pg_base::pg::borrow::PgRef::as_ptr),
    );
    let body = fd_ptr(cte, FD_COMMONTABLEEXPR_CTEQUERY);
    let rec = fd_get(cte, FD_COMMONTABLEEXPR_CTERECURSIVE);
    let mat_m = fd_get(cte, FD_COMMONTABLEEXPR_CTEMATERIALIZED);
    let rcnt = fd_get(cte, FD_COMMONTABLEEXPR_CTEREFCOUNT);
    let cnm = fd_ptr(cte, FD_COMMONTABLEEXPR_CTENAME);
    let b_ct = fd_get(body, FD_QUERY_COMMANDTYPE);
    let b_rm = fd_get(body, FD_QUERY_ROWMARKS);
    let b_so = fd_ptr(body, FD_QUERY_SETOPERATIONS);
    let b_ha = fd_get(body, FD_QUERY_HASAGGS);
    let b_gc = fd_ptr(body, FD_QUERY_GROUPCLAUSE);
    let b_gs = fd_ptr(body, FD_QUERY_GROUPINGSETS);
    let b_hq = fd_ptr(body, FD_QUERY_HAVINGQUAL);
    let r_sc = fd_get(rd, FD_CTEREAD_SCANNABLE);
    let r_map = fd_get(rd, FD_CTEREAD_MAT_AGG_PRODUCER);
    let r_dp = fd_ptr(rd, FD_CTEREAD_DEPS);
    let r_rz = fd_get(rd, FD_CTEREAD_RAISES);
    let r_rzb = fd_get(rd, FD_CTEREAD_RAISES_BELOW);
    let r_bc = fd_ptr(rd, FD_CTEREAD_BODY_COPIES);
    let w_so = fd_get(wk, FD_CTEWALK_SCOPE_ONLY);
    let w_top = fd_ptr(wk, FD_CTEWALK_TOP);
    let w_uc = fd_get(wk, FD_CTEWALK_UNION_COLLAPSED);
    let w_sq = fd_ptr(wk, FD_CTEWALK_SAFE_QUERIES);
    let w_jo = fd_ptr(wk, FD_CTEWALK_JOIN_ORIGINS);
    let w_sl = fd_get(wk, FD_CTEWALK_SHARE_LATERAL);
    let w_lse = fd_get(wk, FD_CTEWALK_LATERAL_SHARE_ELIGIBLE);
    let (mut bar, mut fn_, mut df, mut es) = (
        ptr::null_mut::<sift_abi::PgNode>(),
        ptr::null_mut::<sift_abi::PgNode>(),
        ptr::null_mut::<sift_abi::PgNode>(),
        ptr::null_mut::<sift_abi::PgNode>(),
    );
    let (mut sh, mut sk, mut le, mut ns) = (false, false, false, false);
    let mut copies: c_int = 0;
    let rcnt_i = rcnt as i64;
    // SAFETY: planner query and dependency pointers are null or live PG nodes.
    let (t_r, q_r, b_r, d_r, sq_r) = unsafe {
        (
            sift_pg_base::pg::borrow::PgRef::from_raw(w_top),
            sift_pg_base::pg::borrow::PgRef::from_raw(q),
            sift_pg_base::pg::borrow::PgRef::from_raw(body),
            sift_pg_base::pg::borrow::PgRef::from_raw(r_dp),
            sift_pg_base::pg::borrow::PgRef::from_raw(w_sq),
        )
    };
    if w_so == 0
        && rec == 0
        && mat_m != 2
        && (rcnt_i > 1 || mat_m == 1)
        && !(rcnt_i > 1 && pagg)
        && b_ct == 1
        && b_rm == 0
        && !sift_cte_needs_materialization(b_r, d_r, rcnt_i > 1)?
        && (r_sc != 0 || r_map != 0)
        && rcnt_i <= mc
    {
        let _oc = scan::enter_proof_cx_rs(wk)?;
        let g0 = snapshot::planner_settings();
        let scope_on = (g0.flags & (1 << 2)) != 0;
        let prep_res = if !(scope_on
            && sift_plan_ir::cte::scope_driver::run_cte_dimension_candidate(
                &mut crate::plan::bridge::pg_ast::PgCteHost,
                crate::plan::bridge::pg_ast::from_ptr(cte),
                crate::plan::bridge::pg_ast::from_ptr(w_top),
            )? != 0)
        {
            sift_cte_prepare_safe_queries(t_r, q_r, b_r, d_r, r_rzb != 0, sq_r)?
        } else {
            None
        };
        if let Some((es_new, fwr)) = prep_res {
            es = es_new;
            let ub = w_uc != 0
                || (!b_so.is_null()
                    && sift_plan_ir::cte::read_eval_driver::run_cte_union_all(
                        &mut crate::plan::bridge::pg_ast::PgCteHost,
                        crate::plan::bridge::pg_ast::from_ptr(b_so),
                    )?);
            let fc = fd_ptr(wk, FD_CTEWALK_FOLDED_CACHE);
            let fj_ptr = if !w_jo.is_null() { fd_addr(wk, FD_CTEWALK_FULL_JOIN_ORDER_NEEDED) } else { ptr::null_mut() };
            sh = unsafe {
                pg_try_call(|| {
                    u64::from(sift_cte_readers_raise_alike(
                        w_top.cast(),
                        q.cast(),
                        cte.cast(),
                        fc.cast(),
                        (if ub { 2 } else { 1 }) as u32,
                        (mc as u64) as i32,
                        (&raw mut copies).cast(),
                        es.cast(),
                        fwr,
                        (&raw mut ns).cast(),
                        fj_ptr.cast(),
                        (&raw mut bar).cast(),
                        (&raw mut fn_).cast(),
                        (&raw mut df).cast(),
                    ))
                })
            }? != 0;
        }
        drop(_oc);
        if sh && ns {
            fd_set(wk, FD_CTEWALK_SERIAL_APPEND_NEEDED, 1);
        }
        let _ = pg::free_list(es.cast())?;
    }
    if !sh && r_sc == 0 {
        let _oc = scan::enter_proof_cx_rs(wk)?;
        let fc = fd_ptr(wk, FD_CTEWALK_FOLDED_CACHE);
        let sq = fd_ptr(wk, FD_CTEWALK_SAFE_QUERIES);
        // SAFETY: CTE/query/cache pointers are null or live PG nodes.
        let (c_r, sq_r, fc_r) = unsafe {
            (
                sift_pg_base::pg::borrow::PgRef::from_raw(cte),
                sift_pg_base::pg::borrow::PgRef::from_raw(sq),
                sift_pg_base::pg::borrow::PgRef::from_raw(fc),
            )
        };
        sk = sift_cte_scope_key(c_r, q_r, t_r, sq_r, fc_r)?;
    }
    let mat = w_so == 0
        && !sh
        && !sk
        && rec == 0
        && mat_m == 2
        && rcnt_i > 1
        && pagg
        && (r_sc != 0 || r_map != 0)
        && r_rz == 0
        && r_rzb == 0
        && pg::ast_volatile(body)? == 0;
    if w_so == 0 && !sh && !sk && !mat && (w_sl != 0 || w_lse == 0) {
        let _oc = scan::enter_proof_cx_rs(wk)?;
        le = sift_plan_ir::cte::scan_driver::run_lateral_share_eligible(
            &mut crate::plan::bridge::pg_ast::PgCteHost,
            sift_plan_ir::pg_ast::PgPtr::new(cte),
            sift_plan_ir::pg_ast::PgPtr::new(q),
            sift_plan_ir::pg_ast::PgPtr::new(w_top),
            r_rz != 0,
            r_rzb != 0,
        )?;
    }
    if le {
        fd_set(wk, FD_CTEWALK_LATERAL_SHARE_ELIGIBLE, 1);
    }
    let mut rf = false;
    if sh || sk {
        fd_set(wk, FD_CTEWALK_FOUND, (fd_get(wk, FD_CTEWALK_FOUND) as i64 + 1) as u64);
        fd_set(wk, FD_CTEWALK_SCOPE_KEYS, (fd_get(wk, FD_CTEWALK_SCOPE_KEYS) as i64 + i64::from(sk)) as u64);
        fd_set(cte, FD_COMMONTABLEEXPR_CTEMATERIALIZED, 2);
        if sh {
            let sq2 = pg::append(field_pointer(wk, FD_CTEWALK_SAFE_QUERIES), body)?;
            let km2 = pg::concat_unique(field_pointer(wk, FD_CTEWALK_KEEP_MATERIALIZED), bar.cast())?;
            let fr2 = pg::concat_unique(field_pointer(wk, FD_CTEWALK_FENCE_RTES), fn_.cast())?;
            let df2 = pg::concat_unique(field_pointer(wk, FD_CTEWALK_DEFERRED_FENCE_RTES), df.cast())?;
            let hr2 = pg::append(field_pointer(wk, FD_CTEWALK_HOIST_READS), rd)?;
            set_pointers(
                wk,
                [
                    (FD_CTEWALK_SAFE_QUERIES, sq2),
                    (FD_CTEWALK_KEEP_MATERIALIZED, km2),
                    (FD_CTEWALK_FENCE_RTES, fr2),
                    (FD_CTEWALK_DEFERRED_FENCE_RTES, df2),
                ],
            );
            fd_set_ptr(wk, FD_CTEWALK_HOIST_READS, hr2);
        }
    } else if mat {
        fd_set_batch(
            wk,
            [(FD_CTEWALK_FOUND, (fd_get(wk, FD_CTEWALK_FOUND) as i64 + 1) as u64), (FD_CTEWALK_MATERIALIZED_AGG, 1)],
        );
        fd_set(cte, FD_COMMONTABLEEXPR_CTEMATERIALIZED, 1);
    } else if w_sl != 0 && le {
        let sln = pg::append(field_pointer(wk, FD_CTEWALK_SHARED_LATERAL_NAMES), cnm)?;
        fd_set_batch(
            wk,
            [
                (FD_CTEWALK_FOUND, (fd_get(wk, FD_CTEWALK_FOUND) as i64 + 1) as u64),
                (FD_CTEWALK_MATERIALIZED_LATERAL, 1),
                (FD_CTEWALK_SHARED_LATERAL_NAMES, (sln) as usize as u64),
            ],
        );
        fd_set(cte, FD_COMMONTABLEEXPR_CTEMATERIALIZED, 1);
    } else {
        rf = er
            && w_so == 0
            && r_sc != 0
            && !sift_plan_ir::cte::read_eval_driver::run_cte_inlined(
                &mut crate::plan::bridge::pg_ast::PgCteHost,
                crate::plan::bridge::pg_ast::from_ptr(cte),
            )?
            && rcnt_i > 1
            && b_ha == 0
            && b_gc.is_null()
            && b_gs.is_null()
            && b_hq.is_null();
    }
    let inl = u64::from(sift_plan_ir::cte::read_eval_driver::run_cte_inlined(
        &mut crate::plan::bridge::pg_ast::PgCteHost,
        crate::plan::bridge::pg_ast::from_ptr(cte),
    )?);
    fd_set(rd, FD_CTEREAD_INLINED, inl);
    if sh && inl != 0 {
        fd_set(rd, FD_CTEREAD_EXPANDED_COPIES, copies as i64 as u64);
        if copies > 1 {
            for e in crate::plan::host::client::list_ptrs(r_bc) {
                let ec = fd_get(e, FD_CTECOPIES_COPIES);
                let er_ = fd_ptr(e, FD_CTECOPIES_READ);
                let cur = fd_get(er_, FD_CTEREAD_EXPANDED_COPIES) as i64;
                fd_set(er_, FD_CTEREAD_EXPANDED_COPIES, (cur + (copies as i64 - 1) * (ec as i64)) as u64);
            }
        }
    }
    let _ = pg::free_list(bar.cast())?;
    let _ = pg::free_list(fn_.cast())?;
    let _ = pg::free_list(df.cast())?;
    Ok(rf)
}
