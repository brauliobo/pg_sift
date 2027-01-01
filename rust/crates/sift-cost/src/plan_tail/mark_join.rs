use super::host::*;
use sift_plan_ir::flat_rewrite_driver::{FlatRewriteHost, run_one_table, run_split_ties};
use sift_plan_ir::pg_ast::{
    AstResult, Node, PG_Q_HAS_AGGS, PG_Q_HAS_GROUP_CLAUSE, PG_Q_HAS_GSETS, PG_Q_HAS_ROWMARKS, PG_Q_HAS_SETOPS,
    PG_Q_HAS_SRFS, PG_Q_HAS_SUBLINKS, PG_Q_HAS_WINDOW, PG_Q_SELECT, Predicate,
};

#[derive(Debug)]
pub struct MarkJoin<N> {
    pub eqs: N,
    pub rest: N,
    pub extra: Option<MarkEquality<N>>,
}
#[derive(Debug)]
pub struct MarkEquality<N> {
    pub inner: N,
    pub outer: N,
    pub opno: u32,
    pub coll: u32,
}
pub trait MarkHost: FlatRewriteHost {
    fn tag(&self, n: Node<Self>) -> u64;
    fn sublink(&self, n: Node<Self>) -> (u64, Node<Self>, Node<Self>);
    fn operator(&self, n: Node<Self>) -> (u64, u64, Node<Self>);
    fn target(&self, n: Node<Self>) -> (bool, Node<Self>);
    fn bool_kind(&self, n: Node<Self>) -> u64;
    fn agg(&self, n: Node<Self>) -> (u64, u64);
    fn type_info(&self, n: Node<Self>) -> AstResult<Self, (u64, u64)>;
    fn inner_key(&mut self, n: Node<Self>) -> AstResult<Self, Node<Self>>;
    fn has_sublink(&self, n: Node<Self>) -> Predicate<Self>;
    fn has_local_vars(&self, n: Node<Self>) -> Predicate<Self>;
    fn reads_rls(&self, q: Node<Self>) -> Predicate<Self>;
    fn implicit_ands(&self, n: Node<Self>) -> AstResult<Self, Node<Self>>;
    fn copy_node(&self, n: Node<Self>) -> AstResult<Self, Node<Self>>;
    fn replace_children(
        &mut self,
        n: Node<Self>,
        f: impl FnMut(&mut Self, Node<Self>) -> AstResult<Self, Node<Self>>,
    ) -> AstResult<Self, Node<Self>>;
    fn children(&self, n: Node<Self>, query: bool) -> AstResult<Self, impl Iterator<Item = Node<Self>> + use<Self>>;
    fn set_quals(&self, q: Node<Self>, n: Node<Self>);
    fn set_targets(&self, q: Node<Self>, n: Node<Self>);
    fn unnest(
        &self,
        q: Node<Self>,
        sl: Node<Self>,
        count: bool,
        params: MarkJoin<Node<Self>>,
    ) -> AstResult<Self, (Node<Self>, bool)>;
}
fn is_count_agg<H: MarkHost, C: PlanTailHost<Error = H::Error>>(
    h: &mut H,
    cat: &C,
    a: Node<H>,
) -> Result<bool, H::Error> {
    let (fnoid, opts) = h.agg(a);
    let lvl = opts & 0xFFFF;
    let kind = (opts >> 16) & 0xFF;
    let fnk = cat.expr_func_name_kind(fnoid)?;
    Ok(fnk[0] == PT_FN_COUNT && fnk[1] == PT_OID_PG_CATALOG && lvl == 0 && kind == 0 && !h.contain_vars_lvl1(a)?)
}

fn can_group_eq<H: PlanTailHost>(h: &H, typid: u64, opno: u64, opcoll: u64, inner_coll: u64) -> Result<bool, H::Error> {
    let tc = h.expr_typecache(typid)?;
    if tc[0] == PT_OID_INVALID || tc[1] == PT_OID_INVALID {
        return Ok(false);
    }
    if opcoll != PT_OID_INVALID && opcoll != inner_coll {
        return Ok(false);
    }
    Ok(h.expr_eq_compat(opno, tc[0])? != 0)
}

fn ties_groupable<H: MarkHost, C: PlanTailHost<Error = H::Error>>(h: &mut H, cat: &C, eqs: Node<H>) -> Predicate<H> {
    for eq in h.list_items(eqs) {
        let inner = h.inner_key(eq)?;
        let (it, ic) = h.type_info(inner)?;
        let (opno, coll, _) = h.operator(eq);
        if !can_group_eq(cat, it, opno, coll, ic)? {
            return Ok(false);
        }
    }
    Ok(true)
}
struct MarkCtx<N> {
    q: N,
    apply: bool,
    changed: bool,
    in_where: bool,
    top_conj: bool,
    pos_bool: bool,
    negated: bool,
    done: Vec<(N, N)>,
}

fn can_mark_in<H: MarkHost, C: PlanTailHost<Error = H::Error>>(
    h: &mut H,
    cat: &C,
    mc: &MarkCtx<Node<H>>,
    sl: Node<H>,
) -> Result<Option<MarkJoin<Node<H>>>, H::Error> {
    let (sl_type, op_node, sub) = h.sublink(sl);
    if sl_type != PT_SL_ANY || mc.top_conj || !mc.in_where || !mc.pos_bool || mc.negated {
        return Ok(None);
    }
    if h.tag(op_node) != PT_TAG_OP {
        return Ok(None);
    }
    let (opno, inputcollid, args) = h.operator(op_node);
    let Some((lhs, op_rhs)) = h.list_pair(args) else {
        return Ok(None);
    };
    if h.tag(op_rhs) != PT_TAG_PARAM {
        return Ok(None);
    }
    if !run_one_table(h, sub)? {
        return Ok(None);
    }
    let sqi = h.query_info(sub);
    if (sqi.flags & (PG_Q_HAS_GROUP_CLAUSE | PG_Q_HAS_AGGS)) != 0 {
        return Ok(None);
    }
    let Some(tle0) = h.list_single(sqi.tlist) else {
        return Ok(None);
    };
    let (junk, rhs) = h.target(tle0);
    if junk || h.contain_vars_lvl1(rhs)? || h.contain_volatile(rhs)? || h.node_may_raise(rhs)? {
        return Ok(None);
    }

    if h.contain_volatile(lhs)? || h.has_sublink(lhs)? || !h.has_local_vars(lhs)? || h.node_may_raise(lhs)? {
        return Ok(None);
    }
    let (lt, _) = h.type_info(lhs)?;
    let (rt, rc) = h.type_info(rhs)?;
    let props = cat.expr_op_props(opno, lt, 0)?;
    if props[1] == 0 || props[0] == 0 || !can_group_eq(cat, rt, opno, inputcollid, rc)? {
        return Ok(None);
    }
    let jq = h.join_info(sqi.jointree).quals;
    let (eqs, rest) = if h.contain_vars_lvl1(jq)? {
        let Some((eqs, rest)) = run_split_ties(h, sub)? else { return Ok(None) };
        if !ties_groupable(h, cat, eqs)? {
            return Ok(None);
        }
        (eqs, rest)
    } else {
        (None, if jq.is_some() { h.implicit_ands(jq)? } else { None })
    };
    Ok(Some(MarkJoin {
        eqs,
        rest,
        extra: Some(MarkEquality { inner: rhs, outer: lhs, opno: opno as u32, coll: inputcollid as u32 }),
    }))
}

fn apply_unnest<H: MarkHost>(
    h: &mut H,
    mc: &mut MarkCtx<Node<H>>,
    n: Node<H>,
    is_count: bool,
    params: MarkJoin<Node<H>>,
) -> AstResult<H, Node<H>> {
    if !mc.apply {
        mc.changed = true;
        return Ok(n);
    }
    let orig = h.copy_node(n)?;
    let (result, changed) = h.unnest(mc.q, n, is_count, params)?;
    if changed {
        mc.changed = true;
    }
    mc.done.push((orig, result));
    Ok(result)
}

fn mark_mutator<H: MarkHost, C: PlanTailHost<Error = H::Error>>(
    h: &mut H,
    cat: &C,
    n: Node<H>,
    mc: &mut MarkCtx<Node<H>>,
) -> AstResult<H, Node<H>> {
    if n.is_none() {
        return Ok(None);
    }
    match h.tag(n) {
        PT_TAG_QUERY => Ok(n),
        PT_TAG_LIST => h.replace_children(n, |h, k| mark_mutator(h, cat, k, mc)),
        PT_TAG_BOOL => {
            let b = h.bool_kind(n);
            let (st, sp, sn) = (mc.top_conj, mc.pos_bool, mc.negated);
            if b == PT_BOOL_NOT {
                mc.negated = !sn;
                mc.pos_bool = false;
            } else if b == PT_BOOL_OR {
                mc.top_conj = false;
            }
            let r = h.replace_children(n, |h, k| mark_mutator(h, cat, k, mc))?;
            mc.top_conj = st;
            mc.pos_bool = sp;
            mc.negated = sn;
            Ok(r)
        }
        PT_TAG_SUBLINK => {
            let (sl_type, _, sub) = h.sublink(n);
            if sl_type != PT_SL_ANY || (mc.in_where && !mc.top_conj && mc.pos_bool && !mc.negated) {
                for &(orig, repl) in &mc.done {
                    if h.equal(n, orig)? {
                        return h.copy_node(repl);
                    }
                }
            }
            if sl_type == PT_SL_EXISTS && mc.in_where && !mc.top_conj {
                let sqi = h.query_info(sub);
                if run_one_table(h, sub)? && (sqi.flags & (PG_Q_HAS_GROUP_CLAUSE | PG_Q_HAS_AGGS)) == 0 {
                    if let Some((eqs, rest)) = run_split_ties(h, sub)?
                        && ties_groupable(h, cat, eqs)?
                    {
                        return apply_unnest(h, mc, n, false, MarkJoin { eqs, rest, extra: None });
                    }
                }
            }
            if let Some(m) = can_mark_in(h, cat, mc, n)? {
                return apply_unnest(h, mc, n, false, m);
            }
            if sl_type == PT_SL_EXPR && run_one_table(h, sub)? {
                let sqi = h.query_info(sub);
                if (sqi.flags & PG_Q_HAS_GROUP_CLAUSE) == 0
                    && (sqi.flags & PG_Q_HAS_AGGS) != 0
                    && let Some(tle0) = h.list_single(sqi.tlist)
                {
                    let expr = h.target(tle0).1;
                    if h.tag(expr) == PT_TAG_AGGREF && is_count_agg(h, cat, expr)? && !h.node_may_raise(sqi.tlist)? {
                        if let Some((eqs, rest)) = run_split_ties(h, sub)?
                            && ties_groupable(h, cat, eqs)?
                        {
                            return apply_unnest(h, mc, n, true, MarkJoin { eqs, rest, extra: None });
                        }
                    }
                }
            }
            Ok(n)
        }
        _ => {
            let (st, sp) = (mc.top_conj, mc.pos_bool);
            mc.top_conj = false;
            mc.pos_bool = false;
            let r = h.replace_children(n, |h, k| mark_mutator(h, cat, k, mc))?;
            mc.top_conj = st;
            mc.pos_bool = sp;
            Ok(r)
        }
    }
}

fn unnest_level<H: MarkHost, C: PlanTailHost<Error = H::Error>>(
    h: &mut H,
    cat: &C,
    q: Node<H>,
    apply: bool,
) -> Result<bool, H::Error> {
    let qi = h.query_info(q);
    let need = PG_Q_SELECT | PG_Q_HAS_SUBLINKS;
    let forbid = PG_Q_HAS_GSETS | PG_Q_HAS_WINDOW | PG_Q_HAS_SRFS | PG_Q_HAS_SETOPS | PG_Q_HAS_ROWMARKS;
    if (qi.flags & need) != need || (qi.flags & forbid) != 0 || qi.jointree.is_none() {
        return Ok(false);
    }
    let f = h.join_info(qi.jointree);
    if f.a.is_none() {
        return Ok(false);
    }
    let flat = (qi.flags & (PG_Q_HAS_AGGS | PG_Q_HAS_GROUP_CLAUSE)) == 0;
    let mut mc = MarkCtx {
        q,
        apply,
        changed: false,
        in_where: true,
        top_conj: true,
        pos_bool: true,
        negated: false,
        done: Vec::new(),
    };
    let nq = mark_mutator(h, cat, f.quals, &mut mc)?;
    h.set_quals(q, nq);
    mc.in_where = false;
    mc.top_conj = false;
    mc.pos_bool = false;
    if flat {
        let ntl = mark_mutator(h, cat, qi.tlist, &mut mc)?;
        h.set_targets(q, ntl);
    }
    Ok(mc.changed)
}

fn mark_query_walker<H: MarkHost, C: PlanTailHost<Error = H::Error>>(
    h: &mut H,
    cat: &C,
    n: Node<H>,
    apply: bool,
    found: &mut bool,
) -> Result<(), H::Error> {
    if n.is_none() {
        return Ok(());
    }
    if h.tag(n) != PT_TAG_QUERY {
        for k in h.children(n, false)? {
            mark_query_walker(h, cat, k, apply, found)?;
        }
        return Ok(());
    }
    *found |= unnest_level(h, cat, n, apply)?;
    for k in h.children(n, true)? {
        mark_query_walker(h, cat, k, apply, found)?;
    }
    Ok(())
}

/// Entrypoint for `sift_agg_mark_join_unnest`.
pub fn run_mark_join_unnest<H: MarkHost, C: PlanTailHost<Error = H::Error>>(
    h: &mut H,
    cat: &C,
    q: Node<H>,
    apply: bool,
) -> Result<bool, H::Error> {
    let qi = h.query_info(q);
    if (qi.flags & PG_Q_SELECT) == 0 || (qi.flags & PG_Q_HAS_ROWMARKS) != 0 || h.reads_rls(q)? {
        return Ok(false);
    }
    let mut found = false;
    mark_query_walker(h, cat, q, apply, &mut found)?;
    Ok(found)
}
