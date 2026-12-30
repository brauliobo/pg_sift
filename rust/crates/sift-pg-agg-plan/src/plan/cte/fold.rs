#![cfg(feature = "host-pg")]
use crate::ile::jsonb;
use crate::plan::bridge::pg_ast::pg_list_from;
use crate::plan::bridge::pg_ast::{PgCteHost, pg_contain_volatile};
use crate::plan::cte::leaf::{
    FD_CVIO_ARG, FD_CVIO_RETTYPE, FD_Q_CTES, FD_Q_HAVING, FD_Q_JOINTREE, FD_Q_LIMIT_CNT,
    FD_Q_LIMIT_OFF, FD_Q_RTABLE, FD_Q_SETOPS, FD_Q_TLIST, FD_ROWCMP_OPNOS, FD_RTE_FUNCS,
    FD_RTE_SEC_QUALS, FD_RTE_SELF_REF, FD_RTE_TABLEFUNC, FD_RTE_TABLESAMPLE, FD_RTE_VALUES,
    FD_RTF_EXPR, FD_SCALAR_ARR_OPNO, FoldedEntry, NK_CDOMAIN, NK_CVIO, NK_DISTINCT, NK_FUNC,
    NK_NULLIF, NK_OP, NK_QUERY, NK_ROWCMP, NK_SAOP, PG_RTE_CTE, PG_RTE_SUBQUERY,
    PL_FIRST_NORMAL_OID, fd_get, node_tags, p_lappend, p_list_free, p_list_make3, p_list_make5,
    p_list_nth, p_list_vec, with_folded_cache_mut,
};
use crate::plan::cte::leaf::{fd_ptr, fd_set_ptr};
use crate::plan::cte::tree::{
    WalkCtrl, dummy_cte_rte, no_sql_func, planner_replaces, postagg_raises, strip_sublinks,
    walk_expr,
};
use crate::plan::host::client;
use crate::plan::host::client::read;
use crate::plan::host::cte;
use crate::plan::host::cte::expressions;
use crate::plan::host::pg;
use crate::plan::host::scope::shape::checks;
use core::ffi::c_void;
use core::ptr;
use sift_abi::PgNode;
use sift_host::SiftError;
use sift_plan_ir::cte::body_driver::run_groups_raise;
use sift_plan_ir::cte::fold_driver::{CteFoldHost, run_folded_query};
use sift_plan_ir::pg_ast::PgPtr;
#[derive(Debug)]
pub struct OwnRaisesCxRs {
    pub owner: *mut PgNode,
    pub body: *mut PgNode,
    pub name_ptr: *mut PgNode,
    pub stack_list: *mut PgNode,
}
pub fn folded_query_cached_rs(
    cache: *mut PgNode,
    q: *mut PgNode,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    let (cache, q) = (PgPtr::new(cache), PgPtr::new(q));
    if let Some(Some(f)) = with_folded_cache_mut(cache, |fc| fc.entries.get(&q).map(|e| e.folded)) {
        return Ok(f.raw.cast());
    }
    let mut host = PgCteHost;
    let folded = run_folded_query(&mut host, q)?;
    let _ = with_folded_cache_mut(cache, |fc| {
        fc.entries.insert(
            q,
            FoldedEntry {
                folded,
                own_known: 0,
                own_raises: 0,
                own_pre_scan: 0,
            },
        );
    });
    Ok(folded.raw.cast())
}
impl CteFoldHost for PgCteHost {
    fn spine_fold_blocked(&mut self, n: PgPtr, depth: i32) -> Result<bool, SiftError> {
        let p = n.raw;
        Ok(planner_replaces(p.cast())?
            || checks::outer_refs(PgPtr::new(p), depth as i64 as u64)? != 0
            || pg_contain_volatile(n)?
            || !no_sql_func(p.cast())?)
    }
    fn has_user_func(&mut self, n: PgPtr, stop_at_query: bool) -> Result<bool, SiftError> {
        let jbo = pg::lookup_procedure(0)?.json_builder as u32;
        walk_expr(n.raw, true, &mut |x| {
            let (_, k, _) = node_tags(x);
            match k {
                NK_FUNC => {
                    let fid = read::func_id(x) as u32;
                    if fid >= PL_FIRST_NORMAL_OID && fid != jbo {
                        return Ok(WalkCtrl::Stop);
                    }
                }
                NK_CVIO => {
                    let rt = fd_get(x, FD_CVIO_RETTYPE) as u32;
                    let at =
                        expressions::expression_info(PgPtr::new(fd_ptr(x, FD_CVIO_ARG)))?[0] as u32;
                    if rt >= PL_FIRST_NORMAL_OID || at >= PL_FIRST_NORMAL_OID {
                        return Ok(WalkCtrl::Stop);
                    }
                }
                NK_ROWCMP => {
                    let opnos = fd_ptr(x, FD_ROWCMP_OPNOS);
                    if client::list_oids(opnos).any(|oid| oid >= PL_FIRST_NORMAL_OID) {
                        return Ok(WalkCtrl::Stop);
                    }
                }
                NK_CDOMAIN => return Ok(WalkCtrl::Stop),
                NK_OP | NK_DISTINCT | NK_NULLIF => {
                    if (read::op_no(x) as u32) >= PL_FIRST_NORMAL_OID {
                        return Ok(WalkCtrl::Stop);
                    }
                }
                NK_SAOP => {
                    if (fd_get(x, FD_SCALAR_ARR_OPNO) as u32) >= PL_FIRST_NORMAL_OID {
                        return Ok(WalkCtrl::Stop);
                    }
                }
                NK_QUERY => {
                    return Ok(if stop_at_query {
                        WalkCtrl::Stop
                    } else {
                        WalkCtrl::Skip
                    });
                }
                _ => {}
            }
            Ok(WalkCtrl::Recurse)
        })
    }
    fn eval_consts_caught(&mut self, n: PgPtr) -> Result<Option<PgPtr>, SiftError> {
        let o = pg::evaluate_node(0, n.raw.cast())?;
        Ok((o.ok != 0).then_some(PgPtr::new(o.node.cast())))
    }
    fn query_fold_list3(&mut self, q: PgPtr) -> Result<PgPtr, SiftError> {
        let p = q.raw;
        Ok(PgPtr::new(p_list_make3(
            read::query_target_list(p).cast(),
            fd_ptr(p, FD_Q_JOINTREE),
            fd_ptr(p, FD_Q_HAVING),
        )?))
    }
    fn rte_fold_list5(&mut self, rte: PgPtr) -> Result<PgPtr, SiftError> {
        let r = rte.raw;
        let (vl, fn_, sq, ts, tf) = (
            fd_ptr(r, FD_RTE_VALUES),
            fd_ptr(r, FD_RTE_FUNCS),
            fd_ptr(r, FD_RTE_SEC_QUALS),
            fd_ptr(r, FD_RTE_TABLESAMPLE),
            fd_ptr(r, FD_RTE_TABLEFUNC),
        );
        if vl.is_null() && fn_.is_null() && sq.is_null() && ts.is_null() && tf.is_null() {
            return Ok(PgPtr::default());
        }
        Ok(PgPtr::new(p_list_make5(vl, fn_, sq, ts, tf)?))
    }
    fn rte_finish_folded(&mut self, rte: PgPtr, parts: PgPtr) -> Result<PgPtr, SiftError> {
        let rte_sz = (expressions::plan_sizes()? >> 48) & 0xffff;
        let frte = expressions::alloc_zero(rte_sz)?.cast::<PgNode>();
        expressions::copy_bytes((frte).cast(), rte.raw.cast(), rte_sz)?;
        let fields = [
            FD_RTE_VALUES,
            FD_RTE_FUNCS,
            FD_RTE_SEC_QUALS,
            FD_RTE_TABLESAMPLE,
            FD_RTE_TABLEFUNC,
        ];
        for (index, field) in fields.into_iter().enumerate() {
            fd_set_ptr(
                frte,
                field,
                client::list_ptr(parts.raw.cast(), index as i64).cast::<c_void>(),
            );
        }
        Ok(PgPtr::new(frte))
    }
    fn query_finish_folded(
        &mut self,
        q: PgPtr,
        parts: PgPtr,
        rtes: &[PgPtr],
    ) -> Result<PgPtr, SiftError> {
        let q_sz = (expressions::plan_sizes()? >> 32) & 0xffff;
        let fq = expressions::alloc_zero(q_sz)?.cast::<PgNode>();
        expressions::copy_bytes((fq).cast(), q.raw.cast(), q_sz)?;
        fd_set_ptr(fq, FD_Q_TLIST, client::list_ptr(parts.raw.cast(), 0));
        fd_set_ptr(
            fq,
            FD_Q_JOINTREE,
            client::list_ptr(parts.raw.cast(), 1).cast::<c_void>(),
        );
        fd_set_ptr(
            fq,
            FD_Q_HAVING,
            client::list_ptr(parts.raw.cast(), 2).cast::<c_void>(),
        );
        fd_set_ptr(fq, FD_Q_RTABLE, pg_list_from(rtes.iter().copied())?.raw);
        Ok(PgPtr::new(fq))
    }
    fn rte_has_top_jsonb_srf(&mut self, rte: PgPtr) -> Result<bool, SiftError> {
        let rtf = p_list_nth(client::fd_ptr(rte.raw.cast(), FD_RTE_FUNCS), 0).cast::<c_void>();
        let fe = fd_ptr(rtf, FD_RTF_EXPR);
        if node_tags(fe).1 != NK_FUNC {
            return Ok(false);
        }
        let fid = read::func_id(fe);
        Ok((cte::procedure_flags(fid)? & 16) != 0)
    }
    fn own_raises_lookup(
        &mut self,
        cache: PgPtr,
        orig_q: PgPtr,
        flags: u8,
    ) -> Result<Option<(bool, bool)>, SiftError> {
        let bit = 1u8 << flags;
        Ok(with_folded_cache_mut(cache, |fc| {
            let en = fc.entries.get(&orig_q)?;
            if (en.own_known & bit) == 0 {
                return None;
            }
            Some(((en.own_raises & bit) != 0, (en.own_pre_scan & bit) != 0))
        })
        .flatten())
    }
    fn own_raises_store(
        &mut self,
        cache: PgPtr,
        orig_q: PgPtr,
        flags: u8,
        raises: bool,
        pre_scan: bool,
    ) -> Result<(), SiftError> {
        let _ = with_folded_cache_mut(cache, |fc| {
            if let Some(en) = fc.entries.get_mut(&orig_q) {
                let bit = 1u8 << flags;
                en.own_known |= bit;
                if raises {
                    en.own_raises |= bit;
                } else {
                    en.own_raises &= !bit;
                }
                if pre_scan {
                    en.own_pre_scan |= bit;
                } else {
                    en.own_pre_scan &= !bit;
                }
            }
        });
        Ok(())
    }
    fn prepare_own_raises_chk(
        &mut self,
        f: PgPtr,
        rw: PgPtr,
        needs_copy: bool,
        has_dummy_rte: bool,
    ) -> Result<(PgPtr, PgPtr, bool), SiftError> {
        let q_sz = (expressions::plan_sizes()? >> 32) & 0xffff;
        let mut free_rt = false;
        let chk = if needs_copy {
            let c = expressions::copy_node(f)?.raw;
            let ctx = unsafe { &*(rw.raw.cast::<OwnRaisesCxRs>().cast_const()) };
            let tail = expressions::copy_tail(PgPtr::new(ctx.stack_list), 1)?.raw;
            jsonb::strip_srfs(c, tail, ctx.owner, ctx.body, ctx.name_ptr)?;
            fd_set_ptr(c, FD_Q_CTES, ptr::null_mut::<PgNode>());
            strip_sublinks(c, true)?;
            c
        } else {
            let c = expressions::alloc_zero(q_sz)?;
            expressions::copy_bytes(c, f.raw, q_sz)?;
            fd_set_ptr(c, FD_Q_CTES, ptr::null_mut::<PgNode>());
            if has_dummy_rte {
                let dummy = dummy_cte_rte(ptr::null_mut())?;
                let mut rt = ptr::null_mut();
                for r in p_list_vec(read::query_rtable(f.raw).cast()) {
                    let rk = read::rte_kind(r);
                    let replace = rk == PG_RTE_SUBQUERY
                        || (rk == PG_RTE_CTE && fd_get(r, FD_RTE_SELF_REF) == 0);
                    rt = p_lappend(rt, if replace { dummy } else { r })?;
                }
                fd_set_ptr(c, FD_Q_RTABLE, rt);
                free_rt = true;
            }
            c
        };
        let nq = expressions::alloc_zero(q_sz)?;
        expressions::copy_bytes(nq, chk, q_sz)?;
        fd_set_ptr(nq, FD_Q_JOINTREE, ptr::null_mut::<PgNode>());
        Ok((PgPtr::new(chk), PgPtr::new(nq), free_rt))
    }
    fn rte_exprs_may_raise(&mut self, no_quals: PgPtr, rte: PgPtr) -> Result<bool, SiftError> {
        let r = rte.raw;
        for &fld in &[
            FD_RTE_FUNCS,
            FD_RTE_VALUES,
            FD_RTE_SEC_QUALS,
            FD_RTE_TABLESAMPLE,
            FD_RTE_TABLEFUNC,
        ] {
            let v = fd_ptr(r, fld);
            if !v.is_null() && checks::query_expr_raises(no_quals, PgPtr::new(v))? != 0 {
                return Ok(true);
            }
        }
        Ok(false)
    }
    fn own_raises_pre_scan(
        &mut self,
        f: PgPtr,
        chk: PgPtr,
        no_quals: PgPtr,
        rw: PgPtr,
        direct: u32,
        can_prove_quiet: bool,
    ) -> Result<bool, SiftError> {
        let ctx = unsafe { &*(rw.raw.cast::<OwnRaisesCxRs>().cast_const()) };
        if run_groups_raise(
            self,
            f,
            chk,
            no_quals,
            PgPtr::new(ctx.body),
            direct,
            can_prove_quiet,
        )? {
            return Ok(true);
        }
        let lc = client::fd_ptr(chk.raw, FD_Q_LIMIT_CNT);
        let lo = client::fd_ptr(chk.raw, FD_Q_LIMIT_OFF);
        if checks::limit_raises(PgPtr::new(lc))? != 0 || checks::limit_raises(PgPtr::new(lo))? != 0
        {
            return Ok(true);
        }
        let l5 = p_list_make5(
            read::query_rtable(chk.raw).cast(),
            client::fd_ptr(chk.raw, FD_Q_JOINTREE),
            client::fd_ptr(chk.raw, FD_Q_SETOPS),
            lo,
            lc,
        )?;
        let qr = checks::query_qual_raises(chk, PgPtr::new(l5))? != 0;
        p_list_free(l5);
        Ok(qr)
    }
    fn own_raises_post_scan(
        &mut self,
        chk: PgPtr,
        skip_tlist: bool,
        rest_only: bool,
        float_fold: bool,
    ) -> Result<bool, SiftError> {
        if !skip_tlist && checks::sorts_raise(chk)? != 0 {
            return Ok(true);
        }
        postagg_raises(chk.raw, skip_tlist, rest_only, float_fold)
    }
    fn cleanup_own_raises_chk(
        &mut self,
        chk: PgPtr,
        no_quals: PgPtr,
        free_rtable: bool,
        needs_copy: bool,
    ) -> Result<(), SiftError> {
        if free_rtable {
            p_list_free(read::query_rtable(chk.raw).cast());
        }
        if !needs_copy {
            pg::free(chk.raw.cast())?;
        }
        pg::free(no_quals.raw.cast())?;
        Ok(())
    }
}
