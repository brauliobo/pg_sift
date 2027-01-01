#![cfg(feature = "host-pg")]
use super::leaf::FoldedCache;
use crate::ile::{jsonb, safety};
use crate::plan::bridge::pg_ast::NodePtr;
use crate::plan::bridge::pg_ast::PgCteHost;
use crate::plan::bridge::query_tree::{PlannerTree, with_query};
use crate::plan::cte::leaf::{
    FD_CVIO_ARG, FD_CVIO_RETTYPE, FD_Q_CTES, FD_Q_HAVING, FD_Q_JOINTREE, FD_Q_LIMIT_CNT, FD_Q_LIMIT_OFF, FD_Q_RTABLE,
    FD_Q_SETOPS, FD_Q_TLIST, FD_ROWCMP_OPNOS, FD_RTE_FUNCS, FD_RTE_SEC_QUALS, FD_RTE_SELF_REF, FD_RTE_TABLEFUNC,
    FD_RTE_TABLESAMPLE, FD_RTE_VALUES, FD_RTF_EXPR, FD_SCALAR_ARR_OPNO, FoldedEntry, NK_CDOMAIN, NK_CVIO, NK_DISTINCT,
    NK_FUNC, NK_NULLIF, NK_OP, NK_QUERY, NK_ROWCMP, NK_SAOP, PG_RTE_CTE, PG_RTE_SUBQUERY, PL_FIRST_NORMAL_OID, fd_get,
    node_tags, p_lappend, p_list_free, p_list_nth, p_list_of, with_folded_cache_mut,
};
use crate::plan::cte::leaf::{fd_ptr, fd_set_ptr};
use crate::plan::cte::tree::{
    WalkCtrl, dummy_cte_rte, no_sql_func, planner_replaces, postagg_raises, strip_sublinks, walk_expr,
};
use crate::plan::host::client;
use crate::plan::host::client::read;
use crate::plan::host::cte;
use crate::plan::host::cte::expressions;
use crate::plan::host::pg;
use core::ffi::c_void;
use core::ptr;
use sift_abi::PgNode;
use sift_host::SiftError;
use sift_pg_base::pg::borrow::PgRef;
use sift_plan_ir::cte::body_driver::run_groups_raise;
use sift_plan_ir::cte::fold_driver::{CteFoldHost, run_folded_query};
use sift_plan_ir::pg_ast::PgPtr;
use sift_plan_ir::pg_ast::QueryTree;
pub(crate) struct OwnRaisesCxRs<'p> {
    pub owner: Option<PgRef<'p, PgNode>>,
    pub body: Option<PgRef<'p, PgNode>>,
    pub name: Option<PgRef<'p, core::ffi::c_char>>,
    pub ancestors: Vec<Option<PgRef<'p, PgNode>>>,
}
pub(crate) struct RaiseCheck<'p> {
    query: PgRef<'p, PgNode>,
    no_quals: PgRef<'p, PgNode>,
    free_rtable: bool,
    needs_copy: bool,
}
pub(crate) unsafe fn fold_expression(n: PgPtr, mode: u8, depth: i32) -> Result<(bool, PgPtr), SiftError> {
    unsafe {
        with_query(n.node(), |tree, node| {
            let (ok, out) = sift_plan_ir::cte::fold_driver::run_fold_consts(tree, node, mode, depth)?;
            Ok((ok, PgPtr::new(out.map_or(ptr::null_mut(), PgRef::as_ptr))))
        })
    }
}
pub fn folded_query_cached_rs(cache: PgPtr, q: PgPtr) -> Result<PgPtr, SiftError> {
    unsafe { with_query(q.node(), |tree, node| tree.cached_query(cache, node).map(super::exports::opt_pg)) }
}
impl<'p> PlannerTree<'p> {
    pub(super) fn cached_query(
        &mut self,
        cache: PgPtr,
        node: Option<PgRef<'p, PgNode>>,
    ) -> Result<Option<PgRef<'p, PgNode>>, SiftError> {
        let q = super::exports::opt_pg(node);
        if let Some(Some(f)) = with_folded_cache_mut(cache, |fc| fc.entries.get(&q).map(|e| e.folded)) {
            return Ok(unsafe { PgRef::from_raw(f.node()) });
        }
        let result = match node {
            Some(n) => run_folded_query(self, n)?,
            None => None,
        };
        let folded = super::exports::opt_pg(result);
        let _ = with_folded_cache_mut(cache, |fc| {
            fc.entries.insert(q, FoldedEntry { folded, own_known: 0, own_raises: 0, own_pre_scan: 0 });
        });
        Ok(result)
    }
}
impl<'p> CteFoldHost for PlannerTree<'p> {
    type Cache = PgRef<'p, FoldedCache>;
    type Context = OwnRaisesCxRs<'p>;
    type Check = RaiseCheck<'p>;
    fn spine_fold_blocked(&mut self, n: Self::Node, depth: i32) -> Result<bool, SiftError> {
        let p = n.as_ptr();
        Ok(planner_replaces(p.cast())?
            || safety::outer_refs_node_impl(p, depth)?
            || self.contain_volatile(n)?
            || !no_sql_func(PgPtr::new(p))?)
    }
    fn has_user_func(&mut self, n: Self::Node, stop_at_query: bool) -> Result<bool, SiftError> {
        let jbo = pg::lookup_procedure(0)?.json_builder as u32;
        walk_expr(n.as_ptr(), true, &mut |x| {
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
                    let at = pg::expression_info(fd_ptr(x, FD_CVIO_ARG))?.ty as u32;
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
                    return Ok(if stop_at_query { WalkCtrl::Stop } else { WalkCtrl::Skip });
                }
                _ => {}
            }
            Ok(WalkCtrl::Recurse)
        })
    }
    fn eval_consts_caught(&mut self, n: Self::Node) -> Result<Option<Option<Self::Node>>, SiftError> {
        let o = pg::evaluate_node(0, n.as_ptr())?;
        Ok((o.ok != 0).then(|| unsafe { PgRef::from_raw(o.node.cast()) }))
    }
    fn query_fold_list3(&mut self, q: Self::Node) -> Result<Self::Node, SiftError> {
        let p = q.as_ptr();
        let list = [read::query_target_list(p).cast(), fd_ptr(p, FD_Q_JOINTREE), fd_ptr(p, FD_Q_HAVING)]
            .into_iter()
            .try_fold(ptr::null_mut(), p_lappend)?;
        unsafe { PgRef::from_raw(list) }.ok_or_else(|| SiftError::invalid("missing query fold list"))
    }
    fn rte_fold_list5(&mut self, rte: Self::Node) -> Result<Option<Self::Node>, SiftError> {
        let r = rte.as_ptr();
        let (vl, fn_, sq, ts, tf) = (
            fd_ptr(r, FD_RTE_VALUES),
            fd_ptr(r, FD_RTE_FUNCS),
            fd_ptr(r, FD_RTE_SEC_QUALS),
            fd_ptr(r, FD_RTE_TABLESAMPLE),
            fd_ptr(r, FD_RTE_TABLEFUNC),
        );
        if vl.is_null() && fn_.is_null() && sq.is_null() && ts.is_null() && tf.is_null() {
            return Ok(None);
        }
        let list = [vl, fn_, sq, ts, tf].into_iter().try_fold(ptr::null_mut(), p_lappend)?;
        Ok(unsafe { PgRef::from_raw(list) })
    }
    fn rte_finish_folded(&mut self, rte: Self::Node, parts: Self::Node) -> Result<Self::Node, SiftError> {
        let rte_sz = (expressions::plan_sizes()? >> 48) & 0xffff;
        let frte = expressions::alloc_zero(rte_sz)?.cast::<PgNode>();
        expressions::copy_bytes((frte).cast(), rte.as_ptr(), rte_sz)?;
        let fields = [FD_RTE_VALUES, FD_RTE_FUNCS, FD_RTE_SEC_QUALS, FD_RTE_TABLESAMPLE, FD_RTE_TABLEFUNC];
        for (index, field) in fields.into_iter().enumerate() {
            fd_set_ptr(frte, field, client::list_ptr(parts.as_ptr().cast(), index as i64).cast::<c_void>());
        }
        unsafe { PgRef::from_raw(frte) }.ok_or_else(|| SiftError::invalid("missing folded range table entry"))
    }
    fn query_finish_folded(
        &mut self,
        q: Self::Node,
        parts: Self::Node,
        rtes: &[Self::Node],
    ) -> Result<Self::Node, SiftError> {
        let q_sz = (expressions::plan_sizes()? >> 32) & 0xffff;
        let fq = expressions::alloc_zero(q_sz)?.cast::<PgNode>();
        expressions::copy_bytes((fq).cast(), q.as_ptr(), q_sz)?;
        fd_set_ptr(fq, FD_Q_TLIST, client::list_ptr(parts.as_ptr().cast(), 0));
        fd_set_ptr(fq, FD_Q_JOINTREE, client::list_ptr(parts.as_ptr().cast(), 1).cast::<c_void>());
        fd_set_ptr(fq, FD_Q_HAVING, client::list_ptr(parts.as_ptr().cast(), 2).cast::<c_void>());
        fd_set_ptr(fq, FD_Q_RTABLE, rtes.iter().copied().map(PgRef::as_ptr).try_fold(ptr::null_mut(), p_lappend)?);
        unsafe { PgRef::from_raw(fq) }.ok_or_else(|| SiftError::invalid("missing folded query"))
    }
    fn rte_has_top_jsonb_srf(&mut self, rte: Self::Node) -> Result<bool, SiftError> {
        let rtf = p_list_nth(client::fd_ptr(rte.as_ptr(), FD_RTE_FUNCS), 0).cast::<c_void>();
        let fe = fd_ptr(rtf.cast(), FD_RTF_EXPR);
        if node_tags(fe).1 != NK_FUNC {
            return Ok(false);
        }
        let fid = read::func_id(fe);
        Ok((cte::procedure_flags(fid)? & 16) != 0)
    }
    fn own_raises_lookup(
        &mut self,
        cache: Self::Cache,
        orig_q: Self::Node,
        flags: u8,
    ) -> Result<Option<(bool, bool)>, SiftError> {
        let bit = 1u8 << flags;
        Ok(with_folded_cache_mut(PgPtr::new(cache.as_ptr()), |fc| {
            let en = fc.entries.get(&PgPtr::new(orig_q.as_ptr()))?;
            if (en.own_known & bit) == 0 {
                return None;
            }
            Some(((en.own_raises & bit) != 0, (en.own_pre_scan & bit) != 0))
        })
        .flatten())
    }
    fn own_raises_store(
        &mut self,
        cache: Self::Cache,
        orig_q: Self::Node,
        flags: u8,
        raises: bool,
        pre_scan: bool,
    ) -> Result<(), SiftError> {
        let _ = with_folded_cache_mut(PgPtr::new(cache.as_ptr()), |fc| {
            if let Some(en) = fc.entries.get_mut(&PgPtr::new(orig_q.as_ptr())) {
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
        f: Self::Node,
        ctx: &Self::Context,
        needs_copy: bool,
        has_dummy_rte: bool,
    ) -> Result<Self::Check, SiftError> {
        let q_sz = (expressions::plan_sizes()? >> 32) & 0xffff;
        let mut free_rt = false;
        let chk = if needs_copy {
            let c = pg::ast_copy(f.as_ptr())?;

            let tail = ctx
                .ancestors
                .iter()
                .map(|n| n.map_or(ptr::null_mut(), PgRef::as_ptr))
                .try_fold(ptr::null_mut(), p_lappend)?;
            jsonb::strip_srfs(
                c,
                tail,
                ctx.owner.map_or(ptr::null_mut(), PgRef::as_ptr),
                ctx.body.map_or(ptr::null_mut(), PgRef::as_ptr),
                ctx.name.map_or(ptr::null_mut(), PgRef::as_ptr).cast(),
            )?;
            fd_set_ptr(c, FD_Q_CTES, ptr::null_mut::<PgNode>());
            strip_sublinks(PgPtr::new(c), true)?;
            c
        } else {
            let c = expressions::alloc_zero(q_sz)?;
            expressions::copy_bytes(c, f.as_ptr(), q_sz)?;
            fd_set_ptr(c, FD_Q_CTES, ptr::null_mut::<PgNode>());
            if has_dummy_rte {
                let dummy = dummy_cte_rte(PgPtr::default())?;
                let mut rt = ptr::null_mut();
                for r in self.cells(self.query_info(f).rtable).flatten() {
                    let rk = read::rte_kind(r.as_ptr());
                    let replace =
                        rk == PG_RTE_SUBQUERY || (rk == PG_RTE_CTE && fd_get(r.as_ptr(), FD_RTE_SELF_REF) == 0);
                    rt = p_lappend(rt, if replace { dummy } else { r.as_ptr() })?;
                }
                fd_set_ptr(c, FD_Q_RTABLE, rt);
                free_rt = true;
            }
            c
        };
        let nq = expressions::alloc_zero(q_sz)?;
        expressions::copy_bytes(nq, chk, q_sz)?;
        fd_set_ptr(nq, FD_Q_JOINTREE, ptr::null_mut::<PgNode>());
        let (Some(query), Some(no_quals)) = (unsafe { (PgRef::from_raw(chk), PgRef::from_raw(nq)) }) else {
            return Err(SiftError::invalid("missing query check"));
        };
        Ok(RaiseCheck { query, no_quals, free_rtable: free_rt, needs_copy })
    }
    fn rte_exprs_may_raise(&mut self, check: &Self::Check) -> Result<bool, SiftError> {
        for rte in self.cells(self.query_info(check.query).rtable).flatten() {
            for fld in [FD_RTE_FUNCS, FD_RTE_VALUES, FD_RTE_SEC_QUALS, FD_RTE_TABLESAMPLE, FD_RTE_TABLEFUNC] {
                let v = fd_ptr(rte.as_ptr(), fld);
                if !v.is_null() && safety::query_expr_may_raise_impl(check.no_quals.as_ptr(), v)? {
                    return Ok(true);
                }
            }
        }
        Ok(false)
    }
    fn own_raises_pre_scan(
        &mut self,
        f: Self::Node,
        check: &Self::Check,
        ctx: &Self::Context,
        direct: u32,
        can_prove_quiet: bool,
    ) -> Result<bool, SiftError> {
        let chk = check.query.as_ptr();
        if run_groups_raise(
            &mut PgCteHost,
            PgPtr::new(f.as_ptr()),
            PgPtr::new(chk),
            PgPtr::new(check.no_quals.as_ptr()),
            PgPtr::new(ctx.body.map_or(ptr::null_mut(), PgRef::as_ptr)),
            direct,
            can_prove_quiet,
        )? {
            return Ok(true);
        }
        let lc = client::fd_ptr(chk, FD_Q_LIMIT_CNT);
        let lo = client::fd_ptr(chk, FD_Q_LIMIT_OFF);
        if safety::limit_raises_impl(lc)? || safety::limit_raises_impl(lo)? {
            return Ok(true);
        }
        let l5 = p_list_of(&[
            PgPtr::new(read::query_rtable(chk)),
            PgPtr::new(client::fd_ptr(chk, FD_Q_JOINTREE)),
            PgPtr::new(client::fd_ptr(chk, FD_Q_SETOPS)),
            PgPtr::new(lo),
            PgPtr::new(lc),
        ])?;
        let qr = safety::query_qual_may_raise_impl(chk, l5)?;
        p_list_free(l5);
        Ok(qr)
    }
    fn own_raises_post_scan(
        &mut self,
        check: &Self::Check,
        skip_tlist: bool,
        rest_only: bool,
        float_fold: bool,
    ) -> Result<bool, SiftError> {
        let chk = check.query.as_ptr();
        if !skip_tlist && safety::query_sorts_raise_impl(chk)? {
            return Ok(true);
        }
        postagg_raises(PgPtr::new(chk), skip_tlist, rest_only, float_fold)
    }
    fn cleanup_own_raises_chk(&mut self, check: Self::Check) -> Result<(), SiftError> {
        if check.free_rtable {
            p_list_free(read::query_rtable(check.query.as_ptr()).cast());
        }
        if !check.needs_copy {
            pg::free(check.query.as_ptr())?;
        }
        pg::free(check.no_quals.as_ptr())?;
        Ok(())
    }
}
