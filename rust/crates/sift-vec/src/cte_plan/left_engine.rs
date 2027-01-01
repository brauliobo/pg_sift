//! Full safe-Rust engine for `src/agg/plan/cte_read_left.c` built directly on
//! the shared generic [`PgAstHost`] (`#![forbid(unsafe_code)]`).

use std::collections::BTreeSet;

use sift_plan_ir::query::reader::{ExprReader, NodeReader};

use crate::cte_plan::left_spine::{
    SPINE_ACT_CONTINUE, SPINE_ACT_SERIES, SPINE_ACT_TARGET_SERIES, SPINE_PROOF_DISTINCT, SPINE_PROOF_NONEMPTY,
    const_pair_matches, spine_hop_query_step,
};
use sift_plan_ir::query::records::Handle;

use crate::cte_plan::pg::{
    PgAstExt, PgAstHost, RF_HAS_SEC, RF_LATERAL, RF_SELF_REF, RF_VALUES_NONEMPTY, RK_CTE, RK_GROUP, RK_SUBQUERY,
    RK_VALUES, TAG_CONST, TAG_DISTINCT, TAG_NOT, TAG_OP, TAG_REF, TAG_SETOP, TAG_VAR,
};
use crate::cte_plan::{
    QF_DISTINCT, QF_FROM_ONE_REF, QF_GROUP, QF_GSETS, QF_HAS_AGGS, QF_HAS_JT, QF_HAVING, QF_JT_QUALS, QF_LIMIT,
    QF_OFFSET, QF_ROWMARKS, QF_SELECT, QF_SETOP, QF_SUBLINKS, QF_TARGET_SRFS, QF_WINDOW,
};

pub use crate::cte_plan::left_lat_engine::run_from_contains_rti;
pub use crate::cte_plan::left_lat_engine::run_lat_fn_after_body;
pub use crate::cte_plan::left_lat_engine::run_lat_join_after_uncond;
pub use crate::cte_plan::left_lat_engine::run_lat_subq_after_body;
pub use crate::cte_plan::left_lat_engine::run_quals_ec_safe;

/// Proofs of the left-spine walkers that need the other engines.
pub trait LeftExt: PgAstHost {
    /// Whether the series or VALUES query `q` yields the rows `proof` asks for.
    fn series_nonempty(
        &self,
        q: Self::Node,
        proof: u8,
        target_series: bool,
        outer: &[Self::Node],
        tracked: &[i32],
    ) -> Result<bool, Self::Error>;
    fn folded_query(&self, q: Self::Node) -> Result<Self::Node, Self::Error>;
    /// Whether the lateral function reads only columns that reach an unconditional relation.
    fn lateral_function_ok(&self, func: Self::Node, fn_rte: Self::Node, depth: i32) -> Result<bool, Self::Error>;
    fn projection_source_sub(&self, sub: Self::Node, cross: bool, outer: &[Self::Node]) -> Result<bool, Self::Error>;
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct ConstInfo<N> {
    pub ptr: N,
    pub is_null: bool,
    pub typid: u32,
}

fn read_const<H: PgAstHost>(h: &mut H, ptr: H::Node) -> Result<ConstInfo<H::Node>, H::Error> {
    let f = h.ast().const_fields(ptr)?;
    Ok(ConstInfo { ptr, is_null: f.is_null, typid: f.typid })
}

fn consts_equal<H: PgAstHost>(
    h: &mut H,
    allow_null_eq: bool,
    a: ConstInfo<H::Node>,
    b: ConstInfo<H::Node>,
) -> Result<bool, H::Error> {
    if a.is_null || b.is_null {
        return Ok(const_pair_matches(allow_null_eq, a.is_null, a.typid, b.is_null, b.typid, false));
    }
    let eq = h.ast().equal(a.ptr, b.ptr)?;
    Ok(const_pair_matches(allow_null_eq, false, a.typid, false, b.typid, eq))
}

/// Safe-Rust implementation of `values_multi_nonempty`.
pub(crate) fn run_values_multi<H: PgAstHost>(h: &mut H, rte: H::Node, tracked: &[i32]) -> Result<bool, H::Error> {
    if tracked.is_empty() || rte.is_null() {
        return Ok(false);
    }
    let ri = h.ast().rte_fields(rte)?;
    let vlists = ri.payload;
    let nrows = h.list_len(vlists)?;
    if nrows < 2 || h.ast().volatile(vlists)? || h.ast().replaces(vlists)? || h.ast().outer_ref(vlists)? {
        return Ok(false);
    }
    for &att in tracked {
        let col = att - 1;
        let mut first = H::Node::default();
        let mut col_multi = false;
        for row in h.list_items(vlists)? {
            let rlen = h.list_len(row)?;
            if col < 0 || col >= rlen {
                continue;
            }
            let cell = h.list_nth(row, col)?;
            let Some(folded) = h.fold_spine(cell)? else {
                continue;
            };
            if h.tag(folded)? != TAG_CONST {
                continue;
            }
            if h.ast().const_fields(folded)?.is_null {
                continue;
            }
            if first.is_null() {
                first = folded;
            } else if !h.ast().equal(first, folded)? {
                col_multi = true;
                break;
            }
        }
        if !col_multi {
            return Ok(false);
        }
    }
    Ok(true)
}

/// Safe-Rust implementation of `sift_cte_rte_subquery`.
#[allow(clippy::type_complexity)]
pub fn run_rte_subquery<H: PgAstHost>(
    h: &mut H,
    q: H::Node,
    stack: &[H::Node],
    rti: i32,
    inline_only: bool,
) -> Result<Option<(H::Node, Vec<H::Node>)>, H::Error> {
    let Some(ri) = h.rt_fetch(q, rti)? else {
        return Ok(None);
    };
    let f = ri.flags;
    if (f & (RF_LATERAL | RF_HAS_SEC)) != 0 {
        return Ok(None);
    }
    let kind = f & 0xF;
    if kind == RK_SUBQUERY && !ri.payload.is_null() {
        let mut next = Vec::with_capacity(stack.len() + 1);
        next.push(ri.payload);
        next.extend_from_slice(stack);
        return Ok(Some((ri.payload, next)));
    }
    if kind == RK_CTE && (f & RF_SELF_REF) == 0 {
        let lvl = ri.ctelevelsup as usize;
        if lvl < stack.len() {
            let owner = stack[lvl];
            let ctes = h.qinfo2(owner)?.ctes;
            for cte in h.list_items(ctes)? {
                let ci = h.ast().cte_fields(cte, ri.node)?;
                let cf = ci.flags;
                if (cf & 8) != 0 && (cf & 1) != 0 && (cf & 2) != 0 && (!inline_only || h.cte_inlined(cte)?) {
                    let sub = ci.query;
                    let mut next = Vec::with_capacity(stack.len() - lvl + 1);
                    next.push(sub);
                    next.extend_from_slice(&stack[lvl..]);
                    return Ok(Some((sub, next)));
                }
            }
        }
    }
    Ok(None)
}

/// Safe-Rust implementation of `left_nonempty_walk`.
pub fn run_left_nonempty_walk<H: LeftExt>(
    h: &mut H,
    mut q: H::Node,
    stack: &[H::Node],
    mut node: H::Node,
    proof: u8,
    init_tracked: &[i32],
) -> Result<bool, H::Error> {
    let mut cur_stack = stack.to_vec();
    let mut tracked: BTreeSet<i32> = init_tracked.iter().copied().collect();
    let need_multi = proof != SPINE_PROOF_NONEMPTY;

    for _ in 0..64 {
        if node.is_null() || q.is_null() || h.tag(node)? != TAG_REF {
            break;
        }
        let rti = h.ast().range_ref(node)?;
        let Some(ri) = h.rt_fetch(q, rti)? else {
            break;
        };
        let rf = ri.flags;
        if (rf & (RF_LATERAL | RF_HAS_SEC)) != 0 {
            break;
        }
        if (rf & 0xF) == RK_VALUES {
            if !need_multi {
                return Ok((rf & RF_VALUES_NONEMPTY) != 0);
            }
            let tr: Vec<i32> = tracked.iter().copied().collect();
            return run_values_multi(h, ri.node, &tr);
        }
        let Some((sub, next_stack)) = run_rte_subquery(h, q, &cur_stack, rti, false)? else {
            break;
        };
        q = sub;
        cur_stack = next_stack;
        let qi = h.qinfo(q)?;
        let act = spine_hop_query_step(qi.flags, proof);
        if act == SPINE_ACT_TARGET_SERIES || act == SPINE_ACT_SERIES {
            let tr: Vec<i32> = tracked.iter().copied().collect();
            let outer = if cur_stack.len() > 1 { &cur_stack[1..] } else { &[] };
            return h.series_nonempty(q, proof, act == SPINE_ACT_TARGET_SERIES, outer, &tr);
        }
        if act != SPINE_ACT_CONTINUE {
            break;
        }
        let fl = h.ast().from_fields(qi.jointree)?.list;
        node = h.list_nth(fl, 0)?;
        if need_multi {
            if h.tag(node)? != TAG_REF || tracked.is_empty() {
                break;
            }
            let inner_rti = h.ast().range_ref(node)?;
            let mut next_tracked = BTreeSet::new();
            let mut map_ok = true;
            for &att in &tracked {
                let te = h.ast().get_tle(qi.tlist, att as u64)?;
                if te.is_null() {
                    map_ok = false;
                    break;
                }
                let tf = h.ast().target_fields(te)?;
                if tf.resjunk {
                    map_ok = false;
                    break;
                }
                let Some(folded) = h.fold_spine(tf.expr)? else {
                    map_ok = false;
                    break;
                };
                let vars = h.ast().pull_vars(folded)?;
                let nv = h.list_len(vars)?;
                if nv == 0 {
                    map_ok = false;
                }
                for v in h.list_items(vars)? {
                    let vf = h.ast().var_fields(v)?;
                    if vf.levelsup != 0 || vf.varno as i32 != inner_rti || vf.attno <= 0 {
                        map_ok = false;
                        break;
                    }
                    next_tracked.insert(i32::from(vf.attno));
                }
                h.list_free(vars)?;
                if !map_ok {
                    break;
                }
            }
            tracked = next_tracked;
            if !map_ok || tracked.is_empty() {
                break;
            }
        }
    }
    Ok(false)
}

/// Safe-Rust implementation of `grouped_setop_ok`.
pub fn run_grouped_setop<H: PgAstHost>(
    h: &mut H,
    parent: H::Node,
    stack: &[H::Node],
    node: H::Node,
    depth: i32,
) -> Result<bool, H::Error> {
    let t = h.tag(node)?;
    if t == TAG_REF {
        let rti = h.ast().range_ref(node)?;
        let Some((sub, sub_stack)) = run_rte_subquery(h, parent, stack, rti, true)? else {
            return Ok(false);
        };
        return run_grouped_barrier(h, sub, &sub_stack, depth + 1);
    }
    if t == TAG_SETOP {
        let sf = h.ast().set_fields(node)?;
        return Ok(sf.union_all
            && run_grouped_setop(h, parent, stack, sf.larg, depth)?
            && run_grouped_setop(h, parent, stack, sf.rarg, depth)?);
    }
    Ok(false)
}

/// Safe-Rust implementation of `grouped_barrier_query`.
pub fn run_grouped_barrier<H: PgAstHost>(
    h: &mut H,
    sub: H::Node,
    stack: &[H::Node],
    depth: i32,
) -> Result<bool, H::Error> {
    if depth > 16 || sub.is_null() {
        return Ok(false);
    }
    let qi = h.qinfo(sub)?;
    let qf = qi.flags;
    if (qf & QF_SELECT) == 0 || (qf & (QF_TARGET_SRFS | QF_WINDOW | QF_LIMIT | QF_OFFSET | QF_ROWMARKS)) != 0 {
        return Ok(false);
    }
    if (qf & QF_SETOP) != 0 {
        let setop = h.qinfo2(sub)?.setops;
        return Ok((qf & QF_GSETS) == 0 && run_grouped_setop(h, sub, stack, setop, depth)?);
    }
    if (qf & (QF_HAS_AGGS | QF_GROUP | QF_GSETS)) != 0 {
        return Ok(true);
    }
    if (qf & (QF_HAVING | QF_DISTINCT | QF_SUBLINKS | QF_JT_QUALS)) != 0
        || (qf & (QF_HAS_JT | QF_FROM_ONE_REF)) != (QF_HAS_JT | QF_FROM_ONE_REF)
    {
        return Ok(false);
    }
    let fl = h.ast().from_fields(qi.jointree)?.list;
    let inner_rti = h.ast().range_ref(h.list_nth(fl, 0)?)?;
    let mut seen = BTreeSet::new();
    for te in h.list_items(qi.tlist)? {
        let tf = h.ast().target_fields(te)?;
        if tf.resjunk {
            continue;
        }
        let (et, eu) = h.unwrap_relabel(tf.expr)?;
        if et != TAG_VAR {
            return Ok(false);
        }
        let vf = h.ast().var_fields(eu)?;
        let att = i32::from(vf.attno);
        if vf.levelsup != 0 || vf.varno as i32 != inner_rti || att <= 0 || !seen.insert(att) {
            return Ok(false);
        }
    }
    if seen.is_empty() {
        return Ok(false);
    }
    let Some((inner, sub_stack)) = run_rte_subquery(h, sub, stack, inner_rti, true)? else {
        return Ok(false);
    };
    run_grouped_barrier(h, inner, &sub_stack, depth + 1)
}

/// Safe-Rust implementation of `sift_cte_projection_source`.
pub fn run_projection_source<H: LeftExt>(
    h: &mut H,
    q: H::Node,
    stack: &[H::Node],
    rti: i32,
    cross: bool,
) -> Result<bool, H::Error> {
    let Some(ri) = h.rt_fetch(q, rti)? else {
        return Ok(false);
    };
    let rf = ri.flags;
    if (rf & 0xF) == RK_VALUES {
        if !cross || (rf & (RF_HAS_SEC | RF_LATERAL)) != 0 {
            return Ok(false);
        }
        let Some(folded) = h.fold_spine(ri.payload)? else {
            return Ok(false);
        };
        return Ok(!h.ast().may_raise(folded)?);
    }
    let Some((sub, sub_stack)) = run_rte_subquery(h, q, stack, rti, false)? else {
        return Ok(false);
    };
    let outer = if sub_stack.len() > 1 { &sub_stack[1..] } else { &[] };
    h.projection_source_sub(sub, cross, outer)
}

/// Safe-Rust implementation of `resolve_const_setop`.
pub(crate) fn run_resolve_const_setop<H: PgAstHost>(
    h: &mut H,
    parent: H::Node,
    stack: &[H::Node],
    node: H::Node,
    attno: i32,
    depth: i32,
) -> Result<Option<ConstInfo<H::Node>>, H::Error> {
    if node.is_null() || depth > 16 {
        return Ok(None);
    }
    let t = h.tag(node)?;
    if t == TAG_REF {
        let rti = h.ast().range_ref(node)?;
        let Some(ri) = h.rt_fetch(parent, rti)? else {
            return Ok(None);
        };
        if (ri.flags & 0xF) != RK_SUBQUERY {
            return Ok(None);
        }
        let Some((sub, sub_stack)) = run_rte_subquery(h, parent, stack, rti, false)? else {
            return Ok(None);
        };
        return run_resolve_const_col(h, sub, &sub_stack, attno, depth + 1);
    }
    if t == TAG_SETOP {
        let sf = h.ast().set_fields(node)?;
        if !sf.union_all {
            return Ok(None);
        }
        let Some(lc) = run_resolve_const_setop(h, parent, stack, sf.larg, attno, depth)? else {
            return Ok(None);
        };
        let Some(rc) = run_resolve_const_setop(h, parent, stack, sf.rarg, attno, depth)? else {
            return Ok(None);
        };
        if consts_equal(h, true, lc, rc)? {
            return Ok(Some(lc));
        }
    }
    Ok(None)
}

/// Safe-Rust implementation of `resolve_const_var`.
pub(crate) fn run_resolve_const_var<H: PgAstHost>(
    h: &mut H,
    q: H::Node,
    stack: &[H::Node],
    v: H::Node,
    depth: i32,
) -> Result<Option<ConstInfo<H::Node>>, H::Error> {
    if depth > 16 || q.is_null() || v.is_null() {
        return Ok(None);
    }
    let vf = h.ast().var_fields(v)?;
    let varno = vf.varno as i32;
    let attno = i32::from(vf.attno);
    if vf.levelsup != 0 || attno < 1 {
        return Ok(None);
    }
    let Some(ri) = h.rt_fetch(q, varno)? else {
        return Ok(None);
    };
    let rf = ri.flags;
    if (rf & (RF_LATERAL | RF_HAS_SEC)) != 0 {
        return Ok(None);
    }
    if (rf & 0xF) == RK_VALUES {
        let vlists = ri.payload;
        let nrows = h.list_len(vlists)?;
        if nrows == 0 {
            return Ok(None);
        }
        let mut first: Option<ConstInfo<H::Node>> = None;
        for row in h.list_items(vlists)? {
            if attno > h.list_len(row)? {
                return Ok(None);
            }
            let Some(folded) = h.fold_spine(h.list_nth(row, attno - 1)?)? else {
                return Ok(None);
            };
            if h.tag(folded)? != TAG_CONST {
                return Ok(None);
            }
            let c = read_const(h, folded)?;
            if let Some(f) = first {
                if !consts_equal(h, true, f, c)? {
                    return Ok(None);
                }
            } else {
                first = Some(c);
            }
        }
        return Ok(first);
    }
    let Some((sub, sub_stack)) = run_rte_subquery(h, q, stack, varno, false)? else {
        return Ok(None);
    };
    run_resolve_const_col(h, sub, &sub_stack, attno, depth + 1)
}

/// Safe-Rust implementation of `resolve_const_expr`.
pub(crate) fn run_resolve_const_expr<H: PgAstHost>(
    h: &mut H,
    q: H::Node,
    stack: &[H::Node],
    e: H::Node,
    depth: i32,
) -> Result<Option<ConstInfo<H::Node>>, H::Error> {
    if e.is_null() || depth > 16 {
        return Ok(None);
    }
    let (ut, u) = h.unwrap_relabel(e)?;
    if ut == TAG_CONST {
        return Ok(Some(read_const(h, u)?));
    }
    if !h.ast().contain_var(u)?
        && let Some(folded) = h.fold_spine(u)?
        && h.tag(folded)? == TAG_CONST
    {
        return Ok(Some(read_const(h, folded)?));
    }
    if ut == TAG_VAR {
        let vf = h.ast().var_fields(u)?;
        let varno = vf.varno as i32;
        let attno = i32::from(vf.attno);
        if vf.levelsup == 0
            && let Some(ri) = h.rt_fetch(q, varno)?
            && (ri.flags & 0xF) == RK_GROUP
            && attno >= 1
            && attno <= h.list_len(ri.payload)?
        {
            let gexpr = h.list_nth(ri.payload, attno - 1)?;
            return run_resolve_const_expr(h, q, stack, gexpr, depth + 1);
        }
        let jt = h.qinfo(q)?.jointree;
        if h.ast().unnullable(jt, varno as u64)? {
            return run_resolve_const_var(h, q, stack, u, depth);
        }
    }
    Ok(None)
}

/// Safe-Rust implementation of `resolve_const_col`.
pub(crate) fn run_resolve_const_col<H: PgAstHost>(
    h: &mut H,
    q: H::Node,
    stack: &[H::Node],
    attno: i32,
    depth: i32,
) -> Result<Option<ConstInfo<H::Node>>, H::Error> {
    if depth > 16 || q.is_null() {
        return Ok(None);
    }
    let qi = h.qinfo(q)?;
    if (qi.flags & QF_SELECT) == 0 {
        return Ok(None);
    }
    if (qi.flags & QF_SETOP) != 0 {
        if (qi.flags & QF_GSETS) != 0 {
            return Ok(None);
        }
        let setop = h.qinfo2(q)?.setops;
        return run_resolve_const_setop(h, q, stack, setop, attno, depth);
    }
    let te = h.ast().get_tle(qi.tlist, attno as u64)?;
    if te.is_null() {
        return Ok(None);
    }
    let tf = h.ast().target_fields(te)?;
    if tf.resjunk {
        return Ok(None);
    }
    let Some(c) = run_resolve_const_expr(h, q, stack, tf.expr, depth)? else {
        return Ok(None);
    };
    if (qi.flags & QF_GSETS) == 0 || c.is_null { Ok(Some(c)) } else { Ok(None) }
}

/// Safe-Rust implementation of `conjunct_is_tautology`.
pub(crate) fn run_conjunct_tautology<H: PgAstHost>(
    h: &mut H,
    q: H::Node,
    stack: &[H::Node],
    lrels: H::Node,
    rrels: H::Node,
    c: H::Node,
) -> Result<bool, H::Error> {
    let tg = h.ast().node_info(c, false)?;
    let (ns, op) = if tg.tag == TAG_NOT && !tg.node.is_null() && h.tag(tg.node)? == TAG_DISTINCT {
        (true, tg.node)
    } else if tg.tag == TAG_OP {
        (false, c)
    } else {
        return Ok(false);
    };
    let of = h.ast().operator_fields(op)?;
    if !of.builtin || !of.hashjoin {
        return Ok(false);
    }
    let (at, a) = h.unwrap_relabel(h.list_nth(of.args, 0)?)?;
    let (bt, b) = h.unwrap_relabel(h.list_nth(of.args, 1)?)?;
    if at != TAG_VAR || bt != TAG_VAR {
        return Ok(false);
    }
    let va = h.ast().var_fields(a)?;
    let vb = h.ast().var_fields(b)?;
    let sides = (h.bms_has(lrels, va.varno as i32)? && h.bms_has(rrels, vb.varno as i32)?)
        || (h.bms_has(lrels, vb.varno as i32)? && h.bms_has(rrels, va.varno as i32)?);
    if va.levelsup != 0 || vb.levelsup != 0 || !sides {
        return Ok(false);
    }
    let Some(ca) = run_resolve_const_var(h, q, stack, a, 0)? else {
        return Ok(false);
    };
    let Some(cb) = run_resolve_const_var(h, q, stack, b, 0)? else {
        return Ok(false);
    };
    consts_equal(h, ns, ca, cb)
}

/// Safe-Rust implementation of `sift_cte_left_spine_ok`.
pub fn run_left_spine_ok<H: LeftExt>(h: &mut H, q: H::Node, stack: &[H::Node], j: H::Node) -> Result<bool, H::Error> {
    if j.is_null() {
        return Ok(false);
    }
    let jf = h.ast().join_fields(j)?;
    let (larg, rarg, quals) = (jf.larg, jf.rarg, jf.quals);
    if quals.is_null() || larg.is_null() || h.tag(larg)? != TAG_REF {
        return Ok(false);
    }
    let Some(fq) = h.fold_spine(quals)? else {
        return Ok(false);
    };
    if h.ast().outer_ref(fq)? || h.ast().replaces(fq)? || h.ast().volatile(fq)? || h.ast().may_raise(fq)? {
        return Ok(false);
    }
    // Check right grouped barrier
    if rarg.is_null() || h.tag(rarg)? != TAG_REF {
        return Ok(false);
    }
    let rrti = h.ast().range_ref(rarg)?;
    let Some((rsub, rstack)) = run_rte_subquery(h, q, stack, rrti, true)? else {
        return Ok(false);
    };
    if !run_grouped_barrier(h, rsub, &rstack, 0)? {
        return Ok(false);
    }
    let l_rti = h.ast().range_ref(larg)?;
    let lrels = h.ast().relids_jt(larg)?;
    let rrels = h.ast().relids_jt(rarg)?;
    let conjs = h.ast().ands_implicit(fq)?;
    let mut tracked = BTreeSet::new();
    let mut ok = true;
    for c in h.list_items(conjs)? {
        let vnos = h.ast().pull_varnos(c)?;
        let both = h.bms_overlap(vnos, lrels)? && h.bms_overlap(vnos, rrels)?;
        h.bms_free(vnos)?;
        if !both {
            ok = false;
            break;
        }
        if run_conjunct_tautology(h, q, stack, lrels, rrels, c)? {
            continue;
        }
        let qvars = h.ast().pull_vars(c)?;
        let mut has_lvar = false;
        for v in h.list_items(qvars)? {
            let vf = h.ast().var_fields(v)?;
            if vf.levelsup == 0 && vf.varno as i32 == l_rti {
                if vf.attno <= 0 {
                    ok = false;
                    break;
                }
                tracked.insert(i32::from(vf.attno));
                has_lvar = true;
            }
        }
        h.list_free(qvars)?;
        if !ok || !has_lvar {
            ok = false;
            break;
        }
    }
    h.bms_free(lrels)?;
    h.bms_free(rrels)?;
    if !ok {
        return Ok(false);
    }
    if tracked.is_empty() {
        run_left_nonempty_walk(h, q, stack, larg, SPINE_PROOF_NONEMPTY, &[])
    } else {
        let tr: Vec<i32> = tracked.into_iter().collect();
        run_left_nonempty_walk(h, q, stack, larg, SPINE_PROOF_DISTINCT, &tr)
    }
}
