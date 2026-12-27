//! `PBO_CTE_PG` (1021) and `PBO_GSETS_PG` (1022) over `ap_host`.

#[cfg(feature = "host-pg")]
pub mod cte_dependencies;
#[cfg(feature = "host-pg")]
pub mod gsets;

use crate::plan::host::inlines::{read_fields, set_pointers};
use crate::plan::host::inspect;
use crate::plan::host::invoke;
use crate::plan::host::pg_leaf;
use core::ffi::{CStr, c_int, c_void};
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use super::{bridge, op_d, p2u, pb_cb, u2p};
use crate::plan::host::client::{
    SiftApArgs, arr_rw, fd_addr, fd_batch, fd_get, fd_set, fd_set_batch, list_length, list_ptr,
    node_tags, struct_size,
};
use crate::plan::host::fields::*;

use crate::hooks::sift_derived_predicate_ok;
use crate::hooks::sift_is_score_expr;
use crate::hooks::sift_stats_index_advice;
use crate::hooks::sift_store_ops_for_oid;
use crate::ile::keys_src::sift_agg_plan_bind;
use crate::ile::keys_src::sift_agg_source_close;
use crate::ile::keys_src::sift_agg_source_open;
use crate::ile::periodic_text::sift_agg_text_match;
use crate::ile::safety::agg_aggref_raises;
use crate::plan::cte::exports::sift_cte_collect_deferred_fences;
use crate::plan::cte::exports::sift_cte_dimension_candidate;
use crate::plan::cte::exports::sift_cte_fact_has_competing_index;
use crate::plan::cte::exports::sift_cte_hit_deferred_fences;
use crate::plan::cte::exports::sift_cte_hoist_in_body_and_deps;
use crate::plan::cte::exports::sift_cte_inlined;
use crate::plan::cte::exports::sift_cte_move_readers;
use crate::plan::cte::exports::sift_cte_needs_materialization;
use crate::plan::cte::exports::sift_cte_prepare_filters;
use crate::plan::cte::exports::sift_cte_prepare_safe_queries;
use crate::plan::cte::exports::sift_cte_quiet_dimension;
use crate::plan::cte::exports::sift_cte_readers_raise_alike;
use crate::plan::cte::exports::sift_cte_resolve_rte_values_rows;
use crate::plan::cte::exports::sift_cte_restore_deferred_fences;
use crate::plan::cte::exports::sift_cte_same_join_order;
use crate::plan::cte::exports::sift_cte_scope_key;
use crate::plan::cte::exports::sift_cte_swapped_join_order;
use crate::plan::cte::exports::sift_cte_tag_deferred_fences;
use crate::plan::cte::exports::sift_cte_tag_join_inputs;
use crate::plan::cte::exports::sift_cte_tuplestore_cost;
use crate::plan::cte::exports::sift_cte_union_all;
use crate::plan::cte::exports::sift_cte_wrap_deferred_fences;
use crate::plan::cte::exports::sift_cte_wrap_rte_offset_zero;
use crate::plan::rewrites::plan_core::sift_agg_add_group_path;
use crate::plan::rewrites::plan_core::sift_agg_compile_head;
use crate::plan::rewrites::plan_core::sift_agg_outputs_as_written;
use crate::plan::rewrites::union_collapse::sift_agg_union_cte_collapse;
use crate::plan::rewrites::union_collapse::sift_agg_union_scans_safe;
use crate::plan::scope::col_keys::sift_scope_word_type;
use crate::plan::scope::keymap::sift_keymap_column_refusal;
use crate::plan::scope::route_plan::sift_agg_scope_planned;
use crate::plan::tail::key_push::sift_agg_union_buckets_rewrite;

use crate::plan::host::externs::deparse_expression;

unsafe extern "C" {
    pub fn sift_cte_keep_shared_non_scope_dim(
        c: *const c_void,
        rd: *const c_void,
        wk: *const c_void,
    ) -> bool;
    pub fn sift_cte_lateral_share_eligible(
        c: *const c_void,
        ow: *const c_void,
        top: *const c_void,
        rd: *const c_void,
    ) -> bool;
    pub fn deparse_context_for(alias: *const core::ffi::c_char, relid: u32) -> *mut c_void;
}

#[derive(Debug)]
pub struct AdviceCtx {
    base: *mut c_void,
    natts: i64,
    indkeys: *mut c_void,
    remap: bool,
    valid: bool,
}

pub unsafe extern "C" fn advice_qual_mut(
    n: *mut c_void,
    ctx: *mut c_void,
    st: *mut SiftStatus,
    err: *mut SiftErrBuf,
) -> *mut c_void {
    if n.is_null() {
        return ptr::null_mut();
    }
    let mut out = n;
    // SAFETY: `err` and `st` are valid writable pointers from `ap_walk_mut_op`.
    let rc = unsafe {
        crate::guard::run_ffi(err, || {
            let q = &mut *ctx.cast::<AdviceCtx>();
            let tg = node_tags(n, false).1;
            if tg == 6 {
                let v = pg_leaf::ast_copy(n)?;
                let [lvl, mut att] = fd_batch(v, [FD_VAR_VARLEVELSUP, FD_VAR_VARATTNO]);
                let mut att_i = att as i64;
                if lvl != 0 || att_i <= 0 || (q.remap && att_i > q.natts) {
                    q.valid = false;
                } else if q.remap && !q.indkeys.is_null() {
                    att_i = arr_rw(q.indkeys, 2, (att_i - 1) as u64, false, 1) as i64;
                    att = att_i as u64;
                    fd_set(v, FD_VAR_VARATTNO, att);
                }
                q.valid &= att_i > 0;
                fd_set_batch(
                    v,
                    [
                        (FD_VAR_VARNO, 1),
                        (FD_VAR_VARNOSYN, 1),
                        (FD_VAR_VARATTNOSYN, att),
                    ],
                );
                out = v;
                return Ok(());
            }
            if tg == 8 || tg == 27 {
                q.valid = false;
            }
            out = pg_leaf::mutate_expr(n, advice_qual_mut as *mut c_void, ctx)?;
            Ok(())
        })
    };
    if rc != SiftStatus::Ok {
        unsafe { *st = rc };
    }
    out
}

pub fn members_flags(p: *mut c_void, ok: bool) -> Result<u64, SiftError> {
    let sp = fd_addr(p, FD_AGGPLAN_SPEC);
    read_fields!(
        sp,
        jm = FD_SIFTAGGSPEC_JMEMBERS,
        vq = FD_SIFTAGGSPEC_VQUAL,
        nf = FD_SIFTAGGSPEC_NFILTERS,
        ext = FD_SIFTAGGSPEC_EXT
    );
    let [ops, txt] = fd_batch(p, [FD_AGGPLAN_OPS, FD_AGGPLAN_TEXT]);
    let jb_fl = bridge::tail::json_flags(u2p(ops))?;
    let (pc, ic, ev) = ((jb_fl & 1) != 0, (jb_fl & 2) != 0, (jb_fl & 4) != 0);
    let (mut mp, mut rz) = (false, false);
    for i in 0..list_length(u2p(jm).cast()) as i64 {
        let m = u2p(list_ptr(u2p(jm).cast(), i));
        let ty = inspect::integer_value(u2p(list_ptr(m.cast(), 2)));
        let len = list_length(m.cast()) as i64;
        let last = u2p(list_ptr(m.cast(), len - 1));
        let bc = ty == 16 && node_tags(last, false).1 == 7;
        mp |= !pc && !bc;
        rz |= ty != 25 && !bc;
    }
    Ok(1 | (u64::from(ok) << 1)
        | (u64::from(mp) << 2)
        | (u64::from(ic) << 3)
        | (u64::from(ev) << 4)
        | (u64::from(rz) << 5)
        | (u64::from(vq != 0 || (nf as i64) > 0 || ext != 0 || txt != 0) << 6))
}

#[derive(Default)]
pub(crate) struct WalkStatement {
    pub(crate) statement: *mut c_void,
    pub(crate) found: u64,
}
impl WalkStatement {
    pub(crate) fn execute(&mut self) -> Result<(), sift_host::SiftError> {
        let a = self;

        a.found = u64::from(crate::plan::bridge::ast_helpers::stmt_walk_impl(
            p2u(a.statement),
            p2u(pb_cb(13)),
            0,
            true,
        )?);

        Ok(())
    }
}

#[derive(Default)]
pub(crate) struct StatementFlags {
    pub(crate) statement: *mut c_void,
    pub(crate) flags: u64,
}
impl StatementFlags {
    pub(crate) fn execute(&mut self) -> Result<(), sift_host::SiftError> {
        let a = self;

        let p = p2u(a.statement);
        let b0 = u64::from(crate::plan::bridge::ast_helpers::stmt_walk_impl(
            p,
            p2u(pb_cb(13)),
            0,
            true,
        )?);
        let b1 = u64::from(crate::plan::bridge::ast_helpers::stmt_walk_impl(
            p,
            p2u(pb_cb(13)),
            1,
            true,
        )?);
        let b2 = invoke::call!(sift_agg_scope_planned, bool_ptr, p)?;
        let b3 = u64::from(crate::plan::bridge::ast_helpers::stmt_walk_impl(
            p,
            p2u(pb_cb(14)),
            0,
            true,
        )?);
        a.flags = b0 | (b1 << 1) | (b2 << 2) | (b3 << 3);

        Ok(())
    }
}

#[derive(Default)]
pub(crate) struct CopyReader {
    pub(crate) cursor_options: i64,
    pub(crate) query: *mut c_void,
    pub(crate) query_string: *mut c_void,
    pub(crate) params: *mut c_void,
    pub(crate) explain_state: u64,
}
impl CopyReader {
    pub(crate) fn execute(&mut self) -> Result<(), sift_host::SiftError> {
        let a = self;
        let mut ap = SiftApArgs::default();

        ap.p[..3].copy_from_slice(&[a.query, a.query_string, a.params]);
        ap.i[0] = a.cursor_options;
        a.query = op_d(3, 0, ap)?.p[0];

        Ok(())
    }
}

#[derive(Default)]
pub(crate) struct MoveReaders {
    pub(crate) query: *mut c_void,
}
impl MoveReaders {
    pub(crate) fn execute(&mut self) -> Result<(), sift_host::SiftError> {
        let a = self;

        invoke::call!(sift_cte_move_readers, void_ptr, p2u(a.query))?;

        Ok(())
    }
}

#[derive(Default)]
pub(crate) struct NamedContext {
    pub(crate) parent: *mut sift_abi::HostMemCtx,
    pub(crate) name: *mut c_void,
    pub(crate) length: u64,
}
impl NamedContext {
    pub(crate) fn execute(&mut self) -> Result<(), sift_host::SiftError> {
        let a = self;

        let nm = pg_leaf::duplicate_n(a.name, a.length)?;
        a.parent = pg_leaf::create_context(a.parent.cast(), nm)?.cast();

        Ok(())
    }
}

#[derive(Default)]
pub(crate) struct InitWalk {
    pub(crate) query: *mut c_void,
    pub(crate) walk: *mut c_void,
    pub(crate) scope_only: u64,
}
impl InitWalk {
    pub(crate) fn execute(&mut self) -> Result<(), sift_host::SiftError> {
        let a = self;
        let w = a.walk;
        let mut ap = SiftApArgs::default();

        fd_set_batch(
            w,
            [
                (FD_CTEWALK_TOP, p2u(a.query)),
                (FD_CTEWALK_SCOPE_ONLY, u64::from(a.scope_only != 0)),
                (FD_CTEWALK_PROOF_CX, 0),
                (FD_CTEWALK_FOLDED_CACHE, 0),
            ],
        );
        let [uc, km] = fd_batch(
            w,
            [FD_CTEWALK_UNION_COLLAPSED, FD_CTEWALK_KEEP_MATERIALIZED],
        );
        if uc != 0 && km != 0 {
            let _ = pg_leaf::free_list(u2p(km))?;
            let nkm = invoke::call!(sift_cte_prepare_filters, ptr_ptr_bool, p2u(a.query), 0)?;
            fd_set(w, FD_CTEWALK_KEEP_MATERIALIZED, nkm);
        }
        ap.p[0] = a.query;
        ap.p[1] = w;
        a.query = op_d(3, 1, ap)?.p[0];

        Ok(())
    }
}

#[derive(Default)]
pub(crate) struct ReadCte {
    pub(crate) index: i64,
    pub(crate) count: i64,
    pub(crate) query: *mut c_void,
    pub(crate) cte: *mut c_void,
    pub(crate) reader: *mut c_void,
    pub(crate) walk: *mut c_void,
    pub(crate) accepted: u64,
}
impl ReadCte {
    pub(crate) fn execute(&mut self) -> Result<(), sift_host::SiftError> {
        let a = self;

        let [cte, rd, wk] = [a.cte, a.reader, a.walk];
        if crate::plan::host::client::contains_ptr(
            u2p(fd_get(wk, FD_CTEWALK_KEEP_MATERIALIZED)).cast(),
            cte,
        ) != 0
        {
            a.accepted = 0;
            return Ok(());
        }
        if invoke::call!(
            sift_cte_keep_shared_non_scope_dim,
            bool_ptr_ptr_ptr,
            p2u(cte),
            p2u(rd),
            p2u(wk)
        )? != 0
        {
            fd_set(cte, FD_COMMONTABLEEXPR_CTEMATERIALIZED, 1); // CTEMaterializeAlways
            fd_set(rd, FD_CTEREAD_INLINED, 0);
            a.accepted = 0;
            return Ok(());
        }
        let [bcs, copies] = fd_batch(rd, [FD_CTEREAD_BODY_COPIES, FD_CTEREAD_COPIES]);
        let n = list_length(u2p(bcs).cast()) as usize;
        let bc = pg_leaf::alloc((n.max(1) * 4) as u64)?;
        let be = pg_leaf::alloc((n.max(1) * 4) as u64)?;
        for i in 0..n {
            let e = u2p(list_ptr(u2p(bcs).cast(), i as i64));
            let [ec, er] = fd_batch(e, [FD_CTECOPIES_COPIES, FD_CTECOPIES_READ]);
            let ex = fd_get(u2p(er), FD_CTEREAD_EXPANDED_COPIES);
            arr_rw(bc, 4, i as u64, true, ec);
            arr_rw(be, 4, i as u64, true, ex);
        }
        *a = Self {
            query: bc,
            cte: be,
            reader: u2p(fd_get(cte, FD_COMMONTABLEEXPR_CTEQUERY)),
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
    pub(crate) query: *mut c_void,
    pub(crate) cte: *mut c_void,
    pub(crate) reader: *mut c_void,
    pub(crate) walk: *mut c_void,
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
        read_fields!(
            cte,
            body = FD_COMMONTABLEEXPR_CTEQUERY,
            rec = FD_COMMONTABLEEXPR_CTERECURSIVE,
            mat_m = FD_COMMONTABLEEXPR_CTEMATERIALIZED,
            rcnt = FD_COMMONTABLEEXPR_CTEREFCOUNT,
            cnm = FD_COMMONTABLEEXPR_CTENAME
        );
        let [b_ct, b_rm, b_so, b_ha, b_gc, b_gs, b_hq] = fd_batch(u2p(body), QUERY_SHAPE_FIELDS);
        let [r_sc, r_map, r_dp, r_rz, r_rzb, r_bc] = fd_batch(rd, CTE_READ_FIELDS);
        read_fields!(
            wk,
            w_so = FD_CTEWALK_SCOPE_ONLY,
            w_top = FD_CTEWALK_TOP,
            w_uc = FD_CTEWALK_UNION_COLLAPSED,
            w_sq = FD_CTEWALK_SAFE_QUERIES,
            w_jo = FD_CTEWALK_JOIN_ORIGINS,
            w_sl = FD_CTEWALK_SHARE_LATERAL,
            w_lse = FD_CTEWALK_LATERAL_SHARE_ELIGIBLE
        );
        let (mut bar, mut fn_, mut df, mut es) = (
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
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
            && invoke::call!(
                sift_cte_needs_materialization,
                bool_ptr_ptr_bool,
                body,
                r_dp,
                u64::from(rcnt_i > 1)
            )? == 0
            && (r_sc != 0 || r_map != 0)
            && rcnt_i <= mc
        {
            let oc = u2p(crate::plan::cte::scan::enter_proof_cx_rs(p2u(wk))?);
            let g0 = crate::plan::host::snapshot::planner_settings();
            let scope_on = (g0.flags & (1 << 2)) != 0;
            if !(scope_on
                && invoke::call!(sift_cte_dimension_candidate, u32_ptr_ptr, p2u(cte), w_top)? != 0)
                && invoke::call!(
                    sift_cte_prepare_safe_queries,
                    bool_ptr_ptr_ptr_ptr_bool_ptr_ptr_ptr,
                    w_top,
                    p2u(q),
                    body,
                    r_dp,
                    r_rzb,
                    w_sq,
                    p2u((&mut es as *mut *mut c_void).cast()),
                    p2u((&raw mut fwr).cast())
                )? != 0
            {
                let ub = w_uc != 0
                    || (b_so != 0 && invoke::call!(sift_cte_union_all, bool_ptr, b_so)? != 0);
                let fc = fd_get(wk, FD_CTEWALK_FOLDED_CACHE);
                let fj_ptr = if w_jo != 0 {
                    p2u(fd_addr(wk, FD_CTEWALK_FULL_JOIN_ORDER_NEEDED))
                } else {
                    0
                };
                sh = invoke::call!(
                    sift_cte_readers_raise_alike,
                    bool_ptr_ptr_ptr_ptr_u32_int_ptr_ptr_bool_ptr_ptr_ptr_ptr_ptr,
                    w_top,
                    p2u(q),
                    p2u(cte),
                    fc,
                    if ub { 2 } else { 1 },
                    mc as u64,
                    p2u((&raw mut copies).cast()),
                    p2u(es),
                    u64::from(fwr),
                    p2u((&raw mut ns).cast()),
                    fj_ptr,
                    p2u((&mut bar as *mut *mut c_void).cast()),
                    p2u((&mut fn_ as *mut *mut c_void).cast()),
                    p2u((&mut df as *mut *mut c_void).cast())
                )? != 0;
            }
            let _ = pg_leaf::switch(oc);
            if sh && ns {
                fd_set(wk, FD_CTEWALK_SERIAL_APPEND_NEEDED, 1);
            }
            let _ = pg_leaf::free_list(es)?;
        }
        if !sh && r_sc == 0 {
            let oc = u2p(crate::plan::cte::scan::enter_proof_cx_rs(p2u(wk))?);
            let fc = fd_get(wk, FD_CTEWALK_FOLDED_CACHE);
            sk = invoke::call!(
                sift_cte_scope_key,
                bool_ptr_ptr_ptr_ptr_ptr,
                p2u(cte),
                p2u(q),
                w_top,
                fd_get(wk, FD_CTEWALK_SAFE_QUERIES),
                fc
            )? != 0;
            let _ = pg_leaf::switch(oc);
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
            && pg_leaf::ast_volatile(u2p(body))? == 0;
        if w_so == 0 && !sh && !sk && !mat && (w_sl != 0 || w_lse == 0) {
            let oc = u2p(crate::plan::cte::scan::enter_proof_cx_rs(p2u(wk))?);
            le = invoke::call!(
                sift_cte_lateral_share_eligible,
                bool_ptr_ptr_ptr_ptr,
                p2u(cte),
                p2u(q),
                w_top,
                p2u(rd)
            )? != 0;
            let _ = pg_leaf::switch(oc);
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
                let sq2 = pg_leaf::append(u2p(fd_get(wk, FD_CTEWALK_SAFE_QUERIES)), u2p(body))?;
                let km2 =
                    pg_leaf::concat_unique(u2p(fd_get(wk, FD_CTEWALK_KEEP_MATERIALIZED)), bar)?;
                let fr2 = pg_leaf::concat_unique(u2p(fd_get(wk, FD_CTEWALK_FENCE_RTES)), fn_)?;
                let df2 =
                    pg_leaf::concat_unique(u2p(fd_get(wk, FD_CTEWALK_DEFERRED_FENCE_RTES)), df)?;
                let hr2 = pg_leaf::append(u2p(fd_get(wk, FD_CTEWALK_HOIST_READS)), rd)?;
                set_pointers(
                    wk,
                    [
                        (FD_CTEWALK_SAFE_QUERIES, sq2),
                        (FD_CTEWALK_KEEP_MATERIALIZED, km2),
                        (FD_CTEWALK_FENCE_RTES, fr2),
                        (FD_CTEWALK_DEFERRED_FENCE_RTES, df2),
                    ],
                );
                fd_set(wk, FD_CTEWALK_HOIST_READS, p2u(hr2));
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
            let sln = pg_leaf::append(u2p(fd_get(wk, FD_CTEWALK_SHARED_LATERAL_NAMES)), u2p(cnm))?;
            fd_set_batch(
                wk,
                [
                    (
                        FD_CTEWALK_FOUND,
                        (fd_get(wk, FD_CTEWALK_FOUND) as i64 + 1) as u64,
                    ),
                    (FD_CTEWALK_MATERIALIZED_LATERAL, 1),
                    (FD_CTEWALK_SHARED_LATERAL_NAMES, p2u(sln)),
                ],
            );
            fd_set(cte, FD_COMMONTABLEEXPR_CTEMATERIALIZED, 1);
        } else {
            rf = er
                && w_so == 0
                && r_sc != 0
                && invoke::call!(sift_cte_inlined, bool_ptr, p2u(cte))? == 0
                && rcnt_i > 1
                && b_ha == 0
                && b_gc == 0
                && b_gs == 0
                && b_hq == 0;
        }
        let inl = invoke::call!(sift_cte_inlined, bool_ptr, p2u(cte))?;
        fd_set(rd, FD_CTEREAD_INLINED, inl);
        if sh && inl != 0 {
            fd_set(rd, FD_CTEREAD_EXPANDED_COPIES, copies as i64 as u64);
            if copies > 1 {
                for i in 0..list_length(u2p(r_bc).cast()) as i64 {
                    let e = u2p(list_ptr(u2p(r_bc).cast(), i));
                    let [ec, er_] = fd_batch(e, [FD_CTECOPIES_COPIES, FD_CTECOPIES_READ]);
                    let cur = fd_get(u2p(er_), FD_CTEREAD_EXPANDED_COPIES) as i64;
                    fd_set(
                        u2p(er_),
                        FD_CTEREAD_EXPANDED_COPIES,
                        (cur + (copies as i64 - 1) * (ec as i64)) as u64,
                    );
                }
            }
        }
        let _ = pg_leaf::free_list(bar)?;
        let _ = pg_leaf::free_list(fn_)?;
        let _ = pg_leaf::free_list(df)?;
        a.accepted = u64::from(rf);

        Ok(())
    }
}

const QUERY_SHAPE_FIELDS: [u16; 7] = [
    FD_QUERY_COMMANDTYPE,
    FD_QUERY_ROWMARKS,
    FD_QUERY_SETOPERATIONS,
    FD_QUERY_HASAGGS,
    FD_QUERY_GROUPCLAUSE,
    FD_QUERY_GROUPINGSETS,
    FD_QUERY_HAVINGQUAL,
];
const CTE_READ_FIELDS: [u16; 6] = [
    FD_CTEREAD_SCANNABLE,
    FD_CTEREAD_MAT_AGG_PRODUCER,
    FD_CTEREAD_DEPS,
    FD_CTEREAD_RAISES,
    FD_CTEREAD_RAISES_BELOW,
    FD_CTEREAD_BODY_COPIES,
];
