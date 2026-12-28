#[cfg(feature = "host-pg")]
pub mod cte_dependencies;
#[cfg(feature = "host-pg")]
pub mod gsets;
use super::{bridge, op_d, pb_cb};
use crate::guard;
use crate::hooks::{
    sift_derived_predicate_ok, sift_is_score_expr, sift_stats_index_advice, sift_store_ops_for_oid,
};
use crate::ile::keys_src::{sift_agg_plan_bind, sift_agg_source_close, sift_agg_source_open};
use crate::ile::periodic_text::sift_agg_text_match;
use crate::ile::safety::agg_aggref_raises;
use crate::plan::bridge::ast_helpers;
use crate::plan::cte::exports::{
    sift_cte_collect_deferred_fences, sift_cte_fact_has_competing_index,
    sift_cte_hit_deferred_fences, sift_cte_hoist_in_body_and_deps, sift_cte_needs_materialization,
    sift_cte_prepare_filters, sift_cte_prepare_safe_queries, sift_cte_readers_raise_alike,
    sift_cte_restore_deferred_fences, sift_cte_same_join_order, sift_cte_scope_key,
    sift_cte_swapped_join_order, sift_cte_tag_deferred_fences, sift_cte_tag_join_inputs,
    sift_cte_tuplestore_cost, sift_cte_wrap_deferred_fences, sift_cte_wrap_rte_offset_zero,
};
use crate::plan::cte::scan;
use crate::plan::host::client::fd_ptr;
use crate::plan::host::client::fd_set_ptr;
use crate::plan::host::client::field_pointer;
use crate::plan::host::client::list_node;
use crate::plan::host::client::{
    arr_rw, fd_addr, fd_get, fd_set, fd_set_batch, list_length, list_ptr, node_tags, struct_size,
};
use crate::plan::host::externs::deparse_expression;
use crate::plan::host::fields::*;
use crate::plan::host::inlines::set_pointers;
use crate::plan::host::snapshot;
use crate::plan::host::{inspect, invoke, pg};
use crate::plan::rewrites::plan::{
    sift_agg_add_group_path, sift_agg_compile_head, sift_agg_outputs_as_written,
};
use crate::plan::rewrites::union_collapse::{
    sift_agg_union_cte_collapse, sift_agg_union_scans_safe,
};
use crate::plan::scope::col_keys::sift_scope_word_type;
use crate::plan::scope::keymap::sift_keymap_column_refusal;
use crate::plan::scope::route_plan::sift_agg_scope_planned;
use crate::plan::tail::key_push::sift_agg_union_buckets_rewrite;
use core::ffi::{CStr, c_int, c_void};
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
            out = (pg::mutate_expr(
                n.cast(),
                advice_qual_mut as *mut sift_abi::PgNode,
                ctx.cast(),
            )?)
            .cast();
            Ok(())
        });
        if rc != SiftStatus::Ok {
            *st = rc;
        }
        out
    }
}
pub fn members_flags(p: *mut sift_abi::PgNode, ok: bool) -> Result<u64, SiftError> {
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
    for i in 0..list_length(jm.cast()) as i64 {
        let m = list_node(jm.cast(), i);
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
#[derive(Default)]
pub(crate) struct WalkStatement {
    pub(crate) statement: *mut sift_abi::PgNode,
    pub(crate) found: u64,
}
impl WalkStatement {
    pub(crate) fn execute(&mut self) -> Result<(), sift_host::SiftError> {
        let a = self;
        a.found = u64::from(ast_helpers::stmt_walk_impl(
            a.statement,
            pb_cb(13),
            0,
            true,
        )?);
        Ok(())
    }
}
#[derive(Default)]
pub(crate) struct StatementFlags {
    pub(crate) statement: *mut sift_abi::PgNode,
    pub(crate) flags: u64,
}
impl StatementFlags {
    pub(crate) fn execute(&mut self) -> Result<(), sift_host::SiftError> {
        let a = self;
        let p = a.statement;
        let b0 = u64::from(ast_helpers::stmt_walk_impl(p, pb_cb(13), 0, true)?);
        let b1 = u64::from(ast_helpers::stmt_walk_impl(p, pb_cb(13), 1, true)?);
        let b2 = invoke::bool_ptr(sift_agg_scope_planned as *mut sift_abi::PgNode, p)?;
        let b3 = u64::from(ast_helpers::stmt_walk_impl(p, pb_cb(14), 0, true)?);
        a.flags = b0 | (b1 << 1) | (b2 << 2) | (b3 << 3);
        Ok(())
    }
}
#[derive(Default)]
pub(crate) struct CopyReader {
    pub(crate) cursor_options: i64,
    pub(crate) query: *mut sift_abi::PgNode,
    pub(crate) query_string: *mut sift_abi::PgNode,
    pub(crate) params: *mut sift_abi::PgNode,
    pub(crate) explain_state: *mut sift_abi::PgNode,
}
impl CopyReader {
    pub(crate) fn execute(&mut self) -> Result<(), sift_host::SiftError> {
        let a = self;
        let mut ap = crate::plan::host::operations::ApPlanHooks::default();
        ap.set_p_slice(0, &[a.query, a.query_string, a.params]);
        ap.kind = a.cursor_options;
        a.query = op_d(3, 0, ap)?.query.cast();
        Ok(())
    }
}
#[derive(Default)]
pub(crate) struct MoveReaders {
    pub(crate) query: *mut sift_abi::PgNode,
}
impl MoveReaders {
    pub(crate) fn execute(&mut self) -> Result<(), sift_host::SiftError> {
        let a = self;
        sift_plan_ir::cte::scan_driver::run_move_readers(
            &mut crate::plan::bridge::pg_ast::PgCteHost,
            crate::plan::bridge::pg_ast::from_ptr(a.query.cast()),
        )?;
        Ok(())
    }
}
#[derive(Default)]
pub(crate) struct NamedContext {
    pub(crate) parent: *mut sift_abi::HostMemCtx,
    pub(crate) name: *mut sift_abi::PgNode,
    pub(crate) length: u64,
}
impl NamedContext {
    pub(crate) fn execute(&mut self) -> Result<(), sift_host::SiftError> {
        let a = self;
        let nm = pg::duplicate_n(a.name, a.length)?;
        a.parent = pg::create_context(a.parent.cast(), nm)?.cast();
        Ok(())
    }
}
#[derive(Default)]
pub(crate) struct InitWalk {
    pub(crate) query: *mut sift_abi::PgNode,
    pub(crate) walk: *mut sift_abi::PgNode,
    pub(crate) scope_only: u64,
}
impl InitWalk {
    pub(crate) fn execute(&mut self) -> Result<(), sift_host::SiftError> {
        let a = self;
        let w = a.walk;
        let mut ap = crate::plan::host::operations::ApPlanHooks::default();
        fd_set_ptr(w, FD_CTEWALK_TOP, a.query);
        fd_set(w, FD_CTEWALK_SCOPE_ONLY, u64::from(a.scope_only != 0));
        fd_set_ptr(w, FD_CTEWALK_PROOF_CX, ptr::null_mut::<sift_abi::PgNode>());
        fd_set_ptr(
            w,
            FD_CTEWALK_FOLDED_CACHE,
            ptr::null_mut::<sift_abi::PgNode>(),
        );
        let uc = fd_get(w, FD_CTEWALK_UNION_COLLAPSED);
        let km = fd_ptr(w, FD_CTEWALK_KEEP_MATERIALIZED);
        if uc != 0 && !km.is_null() {
            let _ = pg::free_list(km)?;
            let nkm = invoke::ptr_ptr_bool(
                sift_cte_prepare_filters as *mut sift_abi::PgNode,
                a.query,
                0,
            )?;
            fd_set_ptr(w, FD_CTEWALK_KEEP_MATERIALIZED, nkm);
        }
        ap.query = a.query.cast();
        ap.sql = w.cast();
        a.query = op_d(3, 1, ap)?.query.cast();
        Ok(())
    }
}
#[derive(Default)]
pub(crate) struct ReadCte {
    pub(crate) index: i64,
    pub(crate) count: i64,
    pub(crate) query: *mut sift_abi::PgNode,
    pub(crate) cte: *mut sift_abi::PgNode,
    pub(crate) reader: *mut sift_abi::PgNode,
    pub(crate) walk: *mut sift_abi::PgNode,
    pub(crate) accepted: u64,
}
impl ReadCte {
    pub(crate) fn execute(&mut self) -> Result<(), sift_host::SiftError> {
        let a = self;
        let [cte, rd, wk] = [a.cte, a.reader, a.walk];
        if crate::plan::host::client::contains_ptr(
            field_pointer(wk, FD_CTEWALK_KEEP_MATERIALIZED).cast(),
            cte,
        ) != 0
        {
            a.accepted = 0;
            return Ok(());
        }
        if sift_plan_ir::cte::policy_driver::run_keep_shared_non_scope_dim(
            &mut crate::plan::bridge::pg_ast::PgCteHost,
            sift_plan_ir::pg_ast::PgPtr::new(cte.cast()),
            sift_plan_ir::pg_ast::PgPtr::new(fd_ptr(wk, FD_CTEWALK_TOP).cast()),
            fd_get(wk, FD_CTEWALK_SCOPE_ONLY) != 0,
            fd_get(rd, FD_CTEREAD_RAISES) != 0,
            fd_get(rd, FD_CTEREAD_RAISES_BELOW) != 0,
        )? {
            fd_set(cte, FD_COMMONTABLEEXPR_CTEMATERIALIZED, 1); // CTEMaterializeAlways
            fd_set(rd, FD_CTEREAD_INLINED, 0);
            a.accepted = 0;
            return Ok(());
        }
        let bcs = fd_ptr(rd, FD_CTEREAD_BODY_COPIES);
        let copies = fd_get(rd, FD_CTEREAD_COPIES);
        let n = list_length(bcs.cast()) as usize;
        let bc = pg::alloc((n.max(1) * 4) as u64)?;
        let be = pg::alloc((n.max(1) * 4) as u64)?;
        for i in 0..n {
            let e = list_node(bcs.cast(), i as i64).cast();
            let ec = fd_get(e, FD_CTECOPIES_COPIES);
            let er = fd_ptr(e, FD_CTECOPIES_READ);
            let ex = fd_get(er, FD_CTEREAD_EXPANDED_COPIES);
            arr_rw(bc, 4, i as u64, true, ec);
            arr_rw(be, 4, i as u64, true, ex);
        }
        *a = Self {
            query: bc,
            cte: be,
            reader: field_pointer(cte, FD_COMMONTABLEEXPR_CTEQUERY),
            accepted: 1,
            index: copies as i64,
            count: n as i64,
            ..Default::default()
        };
        Ok(())
    }
}
#[derive(Default)]
pub(crate) struct InlineCte {
    pub(crate) matches: i64,
    pub(crate) query: *mut sift_abi::PgNode,
    pub(crate) cte: *mut sift_abi::PgNode,
    pub(crate) reader: *mut sift_abi::PgNode,
    pub(crate) walk: *mut sift_abi::PgNode,
    pub(crate) accepted: u64,
    pub(crate) flags: u64,
}
impl InlineCte {
    pub(crate) fn execute(&mut self) -> Result<(), sift_host::SiftError> {
        let a = self;
        let [q, cte, rd, wk] = [a.query, a.cte, a.reader, a.walk];
        let mc = a.matches;
        let pagg = (a.flags & 1) != 0;
        let er = (a.flags & 2) != 0;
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
        let (mut sh, mut sk, mut le, mut fwr, mut ns) = (false, false, false, false, false);
        let mut copies: c_int = 0;
        let rcnt_i = rcnt as i64;
        if w_so == 0
            && rec == 0
            && mat_m != 2
            && (rcnt_i > 1 || mat_m == 1)
            && !(rcnt_i > 1 && pagg)
            && b_ct == 1
            && b_rm == 0
            && invoke::bool_ptr_ptr_bool(
                sift_cte_needs_materialization as *mut sift_abi::PgNode,
                body,
                r_dp,
                u64::from(rcnt_i > 1),
            )? == 0
            && (r_sc != 0 || r_map != 0)
            && rcnt_i <= mc
        {
            let oc = scan::enter_proof_cx_rs(wk)?;
            let g0 = snapshot::planner_settings();
            let scope_on = (g0.flags & (1 << 2)) != 0;
            if !(scope_on
                && sift_plan_ir::cte::scope_driver::run_cte_dimension_candidate(
                    &mut crate::plan::bridge::pg_ast::PgCteHost,
                    crate::plan::bridge::pg_ast::from_ptr(cte),
                    crate::plan::bridge::pg_ast::from_ptr(w_top),
                )? != 0)
                && invoke::bool_ptr_ptr_ptr_ptr_bool_ptr_ptr_ptr(
                    sift_cte_prepare_safe_queries as *mut sift_abi::PgNode,
                    w_top,
                    q,
                    body,
                    r_dp,
                    r_rzb,
                    w_sq,
                    (&raw mut es).cast(),
                    (&raw mut fwr).cast(),
                )? != 0
            {
                let ub = w_uc != 0
                    || (!b_so.is_null()
                        && sift_plan_ir::cte::read_eval_driver::run_cte_union_all(
                            &mut crate::plan::bridge::pg_ast::PgCteHost,
                            crate::plan::bridge::pg_ast::from_ptr(b_so),
                        )?);
                let fc = fd_ptr(wk, FD_CTEWALK_FOLDED_CACHE);
                let fj_ptr = if !w_jo.is_null() {
                    fd_addr(wk, FD_CTEWALK_FULL_JOIN_ORDER_NEEDED)
                } else {
                    ptr::null_mut::<sift_abi::PgNode>().cast()
                };
                sh = invoke::bool_ptr_ptr_ptr_ptr_u32_int_ptr_ptr_bool_ptr_ptr_ptr_ptr_ptr(
                    sift_cte_readers_raise_alike as *mut sift_abi::PgNode,
                    w_top,
                    q,
                    cte,
                    fc,
                    if ub { 2 } else { 1 },
                    mc as u64,
                    (&raw mut copies).cast(),
                    es.cast(),
                    u64::from(fwr),
                    (&raw mut ns).cast(),
                    fj_ptr,
                    (&raw mut bar).cast(),
                    (&raw mut fn_).cast(),
                    (&raw mut df).cast(),
                )? != 0;
            }
            let _ = pg::switch(oc);
            if sh && ns {
                fd_set(wk, FD_CTEWALK_SERIAL_APPEND_NEEDED, 1);
            }
            let _ = pg::free_list(es.cast())?;
        }
        if !sh && r_sc == 0 {
            let oc = scan::enter_proof_cx_rs(wk)?;
            let fc = fd_ptr(wk, FD_CTEWALK_FOLDED_CACHE);
            sk = invoke::bool_ptr_ptr_ptr_ptr_ptr(
                sift_cte_scope_key as *mut sift_abi::PgNode,
                cte,
                q,
                w_top,
                fd_ptr(wk, FD_CTEWALK_SAFE_QUERIES),
                fc,
            )? != 0;
            let _ = pg::switch(oc);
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
            let oc = scan::enter_proof_cx_rs(wk)?;
            le = sift_plan_ir::cte::scan_driver::run_lateral_share_eligible(
                &mut crate::plan::bridge::pg_ast::PgCteHost,
                sift_plan_ir::pg_ast::PgPtr::new(cte.cast()),
                sift_plan_ir::pg_ast::PgPtr::new(q.cast()),
                sift_plan_ir::pg_ast::PgPtr::new(w_top.cast()),
                r_rz != 0,
                r_rzb != 0,
            )?;
            let _ = pg::switch(oc);
        }
        if le {
            fd_set(wk, FD_CTEWALK_LATERAL_SHARE_ELIGIBLE, 1);
        }
        let mut rf = false;
        if sh || sk {
            fd_set(
                wk,
                FD_CTEWALK_FOUND,
                (fd_get(wk, FD_CTEWALK_FOUND) as i64 + 1) as u64,
            );
            fd_set(
                wk,
                FD_CTEWALK_SCOPE_KEYS,
                (fd_get(wk, FD_CTEWALK_SCOPE_KEYS) as i64 + i64::from(sk)) as u64,
            );
            fd_set(cte, FD_COMMONTABLEEXPR_CTEMATERIALIZED, 2);
            if sh {
                let sq2 = pg::append(field_pointer(wk, FD_CTEWALK_SAFE_QUERIES), body)?;
                let km2 =
                    pg::concat_unique(field_pointer(wk, FD_CTEWALK_KEEP_MATERIALIZED), bar.cast())?;
                let fr2 = pg::concat_unique(field_pointer(wk, FD_CTEWALK_FENCE_RTES), fn_.cast())?;
                let df2 = pg::concat_unique(
                    field_pointer(wk, FD_CTEWALK_DEFERRED_FENCE_RTES),
                    df.cast(),
                )?;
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
                [
                    (
                        FD_CTEWALK_FOUND,
                        (fd_get(wk, FD_CTEWALK_FOUND) as i64 + 1) as u64,
                    ),
                    (FD_CTEWALK_MATERIALIZED_AGG, 1),
                ],
            );
            fd_set(cte, FD_COMMONTABLEEXPR_CTEMATERIALIZED, 1);
        } else if w_sl != 0 && le {
            let sln = pg::append(field_pointer(wk, FD_CTEWALK_SHARED_LATERAL_NAMES), cnm)?;
            fd_set_batch(
                wk,
                [
                    (
                        FD_CTEWALK_FOUND,
                        (fd_get(wk, FD_CTEWALK_FOUND) as i64 + 1) as u64,
                    ),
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
                for i in 0..list_length(r_bc.cast()) as i64 {
                    let e = list_node(r_bc.cast(), i).cast();
                    let ec = fd_get(e, FD_CTECOPIES_COPIES);
                    let er_ = fd_ptr(e, FD_CTECOPIES_READ);
                    let cur = fd_get(er_, FD_CTEREAD_EXPANDED_COPIES) as i64;
                    fd_set(
                        er_,
                        FD_CTEREAD_EXPANDED_COPIES,
                        (cur + (copies as i64 - 1) * (ec as i64)) as u64,
                    );
                }
            }
        }
        let _ = pg::free_list(bar.cast())?;
        let _ = pg::free_list(fn_.cast())?;
        let _ = pg::free_list(df.cast())?;
        a.accepted = u64::from(rf);
        Ok(())
    }
}
