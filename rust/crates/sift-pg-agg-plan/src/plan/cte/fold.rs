#![cfg(feature = "host-pg")]
use super::leaf::FoldedCache;
use crate::ile::{jsonb, safety};
use crate::pg::borrow_node;
use crate::pg::{NodeOpt, opt_abi, planner_node, planner_oids, required_node};
use crate::plan::bridge::pg_ast::PgCteHost;
use crate::plan::bridge::query_tree::PlannerTree;
use crate::plan::cte::leaf::{
    FoldedEntry, NK_CDOMAIN, NK_CVIO, NK_DISTINCT, NK_FUNC, NK_NULLIF, NK_OP, NK_QUERY, NK_ROWCMP, NK_SAOP, PG_RTE_CTE,
    PG_RTE_SUBQUERY, PL_FIRST_NORMAL_OID, node_tags, p_lappend, p_list_free, with_folded_cache_mut,
};
use crate::plan::cte::tree::{
    WalkCtrl, dummy_cte_rte, no_sql_func, planner_replaces, postagg_raises, strip_sublinks, walk_expr,
};
use crate::plan::fields::{child, required, set_fields};
use crate::plan::host::client::read;
use crate::plan::host::cte::expressions;
use crate::plan::host::{client, cte, pg};
use core::ptr;
use sift_abi::PgNode;
use sift_host::SiftError;
use sift_pg_base::pg::borrow::{PgRef, PgRefOpt};
use sift_pg_sys::pg as sys;
use sift_plan_ir::cte::body_driver::run_groups_raise;
use sift_plan_ir::cte::fold_driver::{CteFoldHost, run_folded_query};
use sift_plan_ir::pg_ast::QueryTree;
pub(crate) struct OwnRaisesCxRs<'p> {
    pub owner: NodeOpt<'p>,
    pub body: NodeOpt<'p>,
    pub name: Option<PgRef<'p, core::ffi::c_char>>,
    pub ancestors: Vec<NodeOpt<'p>>,
}
pub(crate) struct RaiseCheck<'p> {
    query: PgRef<'p, PgNode>,
    no_quals: PgRef<'p, PgNode>,
    free_rtable: bool,
    needs_copy: bool,
}
pub(crate) fn fold_expression(n: NodeOpt<'_>, mode: u8, depth: i32) -> Result<(bool, NodeOpt<'_>), SiftError> {
    sift_plan_ir::cte::fold_driver::run_fold_consts(&mut PlannerTree::default(), n, mode, depth)
}
pub fn folded_query_cached_rs<'pg>(cache: NodeOpt<'pg>, q: NodeOpt<'pg>) -> Result<NodeOpt<'pg>, SiftError> {
    PlannerTree::default().cached_query(cache, q)
}
impl<'p> PlannerTree<'p> {
    pub(super) fn cached_query(&mut self, cache: NodeOpt<'p>, q: NodeOpt<'p>) -> Result<NodeOpt<'p>, SiftError> {
        if let Some(Some(f)) = with_folded_cache_mut(cache, |fc| fc.entries.get(&q).map(|e| e.folded)) {
            return Ok(f);
        }
        let folded = match q {
            Some(n) => run_folded_query(self, n)?,
            None => None,
        };
        with_folded_cache_mut(cache, |fc| {
            fc.entries.insert(q, FoldedEntry { folded, own_known: 0, own_raises: 0, own_pre_scan: 0 });
        });
        Ok(folded)
    }
}
impl<'p> CteFoldHost for PlannerTree<'p> {
    type Cache = PgRef<'p, FoldedCache<'p>>;
    type Context = OwnRaisesCxRs<'p>;
    type Check = RaiseCheck<'p>;
    fn spine_fold_blocked(&mut self, n: Self::Node, depth: i32) -> Result<bool, SiftError> {
        let p = n.as_ptr();
        Ok(planner_replaces(Some(n))?
            || safety::outer_refs_node_impl(planner_node(&p), depth)?
            || self.contain_volatile(n)?
            || !no_sql_func(Some(n))?)
    }
    fn has_user_func(&mut self, n: Self::Node, stop_at_query: bool) -> Result<bool, SiftError> {
        let jbo = pg::lookup_procedure(0)?.json_builder as u32;
        walk_expr(Some(n), true, &mut |x| {
            let x_node = x;
            let x = x_node.as_ptr();
            let (_, k, _) = node_tags(x_node);
            match k {
                NK_FUNC => {
                    let fid = read::func_id(planner_node(&x)) as u32;
                    if fid >= PL_FIRST_NORMAL_OID && fid != jbo {
                        return Ok(WalkCtrl::Stop);
                    }
                }
                NK_CVIO => {
                    let node = required_node::<sys::CoerceViaIO>(&x)?;
                    let rt = node.resulttype();
                    let at = pg::expression_info(node.arg().as_ptr().cast())?.ty as u32;
                    if rt >= PL_FIRST_NORMAL_OID || at >= PL_FIRST_NORMAL_OID {
                        return Ok(WalkCtrl::Stop);
                    }
                }
                NK_ROWCMP => {
                    let opnos = required_node::<sys::RowCompareExpr>(&x)?.opnos().as_ptr().cast();
                    if planner_oids(&(opnos as *mut PgNode)).iter().any(|oid| oid >= PL_FIRST_NORMAL_OID) {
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
                    if (required_node::<sys::ScalarArrayOpExpr>(&x)?.opno() as u32) >= PL_FIRST_NORMAL_OID {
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
        let query_ref = required_node::<sys::Query>(&p)?;
        let list = [
            read::query_target_list(planner_node(&p)).cast(),
            query_ref.jointree().as_ptr().cast::<PgNode>(),
            query_ref.having_qual().as_ptr().cast::<PgNode>(),
        ]
        .into_iter()
        .map(|raw| unsafe { PgRef::from_raw(raw) })
        .try_fold(None, p_lappend)?;
        list.ok_or_else(|| SiftError::invalid("missing query fold list"))
    }
    fn rte_fold_list5(&mut self, rte: Self::Node) -> Result<Option<Self::Node>, SiftError> {
        let r = rte.as_ptr();
        let entry = required_node::<sys::RangeTblEntry>(&r)?;
        let (vl, fn_, sq, ts, tf) = (
            entry.values_lists().as_ptr().cast::<PgNode>(),
            entry.functions().as_ptr().cast::<PgNode>(),
            entry.security_quals().as_ptr().cast::<PgNode>(),
            entry.tablesample().as_ptr().cast::<PgNode>(),
            entry.tablefunc().as_ptr().cast::<PgNode>(),
        );
        if vl.is_null() && fn_.is_null() && sq.is_null() && ts.is_null() && tf.is_null() {
            return Ok(None);
        }
        let list =
            [vl, fn_, sq, ts, tf].into_iter().map(|raw| unsafe { PgRef::from_raw(raw) }).try_fold(None, p_lappend)?;
        Ok(list)
    }
    fn rte_finish_folded(&mut self, rte: Self::Node, parts: Self::Node) -> Result<Self::Node, SiftError> {
        let frte = expressions::shallow_copy(crate::plan::fields::required::<sys::RangeTblEntry>(Some(rte))?)?;
        set_fields!(
            frte,
            RangeTblEntry,
            values_lists = client::list_ptr(parts.as_ptr().cast(), 0).cast(),
            functions = client::list_ptr(parts.as_ptr().cast(), 1).cast(),
            securityQuals = client::list_ptr(parts.as_ptr().cast(), 2).cast(),
            tablesample = client::list_ptr(parts.as_ptr().cast(), 3).cast(),
            tablefunc = client::list_ptr(parts.as_ptr().cast(), 4).cast(),
        );
        unsafe { PgRef::from_raw(frte) }.ok_or_else(|| SiftError::invalid("missing folded range table entry"))
    }
    fn query_finish_folded(
        &mut self,
        q: Self::Node,
        parts: Self::Node,
        rtes: &[Self::Node],
    ) -> Result<Self::Node, SiftError> {
        let fq_copy = expressions::shallow_query(Some(q))?;
        let fq = fq_copy.as_ptr();
        set_fields!(
            fq,
            Query,
            targetList = client::list_ptr(parts.as_ptr().cast(), 0).cast(),
            jointree = client::list_ptr(parts.as_ptr().cast(), 1).cast(),
            havingQual = client::list_ptr(parts.as_ptr().cast(), 2).cast(),
            rtable = rtes.iter().copied().map(Some).try_fold(None, p_lappend)?.as_ptr().cast(),
        );
        Ok(fq_copy)
    }
    fn rte_has_top_jsonb_srf(&mut self, rte: Self::Node) -> Result<bool, SiftError> {
        let functions = required::<sys::RangeTblEntry>(Some(rte))?.functions();
        let fe = crate::pg::opt_abi(functions.of::<sys::RangeTblFunction>().next().and_then(|f| f.funcexpr()));
        if node_tags(fe).1 != NK_FUNC {
            return Ok(false);
        }
        let fid = read::func_id(crate::plan::fields::typed(fe));
        Ok((cte::procedure_flags(fid)? & 16) != 0)
    }
    fn own_raises_lookup(
        &mut self,
        cache: Self::Cache,
        orig_q: Self::Node,
        flags: u8,
    ) -> Result<Option<(bool, bool)>, SiftError> {
        let bit = 1u8 << flags;
        Ok(with_folded_cache_mut(opt_abi(Some(cache)), |fc| {
            let en = fc.entries.get(&Some(orig_q))?;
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
        let _ = with_folded_cache_mut(opt_abi(Some(cache)), |fc| {
            if let Some(en) = fc.entries.get_mut(&Some(orig_q)) {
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
        let mut free_rt = false;
        let query = if needs_copy {
            let copied = expressions::copy_node(Some(f))?.ok_or_else(|| SiftError::invalid("missing query check"))?;
            let c = copied.as_ptr();

            let tail = ctx.ancestors.iter().copied().try_fold(None, expressions::append)?;
            jsonb::strip_srfs(Some(copied), tail, ctx.owner, ctx.body, opt_abi(ctx.name))?;
            set_fields!(c, Query, cteList = ptr::null_mut());
            strip_sublinks(Some(copied), true)?;
            copied
        } else {
            let copied = expressions::shallow_query(Some(f))?;
            let c = copied.as_ptr();
            set_fields!(c, Query, cteList = ptr::null_mut());
            if has_dummy_rte {
                let dummy = dummy_cte_rte(None)?;
                let mut rt = ptr::null_mut();
                for r in self.cells(self.query_info(f).rtable).flatten() {
                    let rk = read::rte_kind(planner_node(&r.as_ptr().cast()));
                    let replace = rk == PG_RTE_SUBQUERY
                        || (rk == PG_RTE_CTE
                            && !planner_node::<sys::RangeTblEntry>(&r.as_ptr()).is_some_and(|v| v.self_reference()));
                    rt = p_lappend(unsafe { borrow_node(rt) }, unsafe {
                        borrow_node(if replace { dummy.as_ptr() } else { r.as_ptr() })
                    })
                    .map(PgRefOpt::as_ptr)?;
                }
                set_fields!(c, Query, rtable = rt.cast());
                free_rt = true;
            }
            copied
        };
        let no_quals = expressions::shallow_query(Some(query))?;
        set_fields!(no_quals.as_ptr(), Query, jointree = ptr::null_mut());
        Ok(RaiseCheck { query, no_quals, free_rtable: free_rt, needs_copy })
    }
    fn rte_exprs_may_raise(&mut self, check: &Self::Check) -> Result<bool, SiftError> {
        for rte in self.cells(self.query_info(check.query).rtable).flatten() {
            let entry = required::<sys::RangeTblEntry>(Some(rte))?;
            for v in [
                entry.functions().as_ptr().cast::<PgNode>(),
                entry.values_lists().as_ptr().cast::<PgNode>(),
                entry.security_quals().as_ptr().cast::<PgNode>(),
                entry.tablesample().as_ptr().cast::<PgNode>(),
                entry.tablefunc().as_ptr().cast::<PgNode>(),
            ] {
                if !v.is_null()
                    && safety::query_expr_may_raise_impl(
                        required_node(&check.no_quals.as_ptr().cast())?,
                        planner_node(&v),
                    )?
                {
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
            &mut PgCteHost::default(),
            Some(f),
            Some(check.query),
            Some(check.no_quals),
            ctx.body,
            direct,
            can_prove_quiet,
        )? {
            return Ok(true);
        }
        let lc = child!(Some(check.query), Query, limit_count);
        let lo = child!(Some(check.query), Query, limit_offset);
        if safety::limit_raises_impl(planner_node(&lc.as_ptr()))?
            || safety::limit_raises_impl(planner_node(&lo.as_ptr()))?
        {
            return Ok(true);
        }
        let l5 = crate::plan::bridge::pg_ast::pg_list_from([
            child!(Some(check.query), Query, rtable),
            child!(Some(check.query), Query, jointree),
            child!(Some(check.query), Query, set_operations),
            lo,
            lc,
        ])?;
        let qr = safety::query_qual_may_raise_impl(required_node(&chk)?, planner_node(&l5.as_ptr()))?;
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
        if !skip_tlist && safety::sorts_raise(required_node(&chk)?)? {
            return Ok(true);
        }
        postagg_raises(Some(check.query), skip_tlist, rest_only, float_fold)
    }
    fn cleanup_own_raises_chk(&mut self, check: Self::Check) -> Result<(), SiftError> {
        if check.free_rtable {
            p_list_free(crate::plan::fields::child!(Some(check.query), Query, rtable));
        }
        if !check.needs_copy {
            pg::free(check.query.as_ptr())?;
        }
        pg::free(check.no_quals.as_ptr())?;
        Ok(())
    }
}
