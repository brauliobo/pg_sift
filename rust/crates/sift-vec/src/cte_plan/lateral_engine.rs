//! Full safe-Rust engine for `src/agg/plan/lateral_inline.c` built on
//! [`PgAstHost`] (`#![forbid(unsafe_code)]`).

use std::collections::BTreeSet;

use sift_plan_ir::query::records::Handle;

use sift_plan_ir::query::reader::{ExprReader, NodeReader};

use crate::cte_plan::lateral::{
    is_fromless_row, is_function_rows, is_joined_rows, is_one_row_shape, is_plain_rows, is_raising_lookup_shape,
    mapping_subquery_shape_ok,
};
use crate::cte_plan::left_engine::run_rte_subquery;
use crate::cte_plan::pg::{
    PgAstExt, PgAstHost, RF_LATERAL, RF_SEC_BARRIER, RK_CTE, RK_FUNCTION, RK_RELATION, RK_SUBQUERY, TAG_CONST,
    TAG_FROM, TAG_FUNC, TAG_JOIN, TAG_REF, TAG_VAR,
};
use crate::cte_plan::{
    JOIN_KIND_INNER, JOIN_KIND_LEFT, QF_GROUP, QF_GSETS, QF_HAS_AGGS, QF_ROWMARKS, QF_SELECT, QF_SETOP, QF_SUBLINKS,
    QF_TARGET_SRFS, QF_WINDOW,
};

/// The lateral join to inline: `rte` on the right of `join`, which sits in the slot `at` of `query`.
#[derive(Clone, Copy, Debug)]
pub struct InlineSite<N, S> {
    pub query: N,
    pub at: S,
    pub rti: i32,
    pub join: N,
    pub rte: N,
    pub fromless: bool,
}

/// A dimension `unnest` join `join`, in the slot `at`, and the place `member` it moves to.
#[derive(Clone, Copy, Debug)]
pub struct UnnestMove<N, S> {
    pub query: N,
    pub at: S,
    pub urti: i32,
    pub join: N,
    pub member: S,
    pub array: N,
}

/// Rewrites and proofs the lateral passes need from the host; a slot is a place in the tree that holds a node.
pub trait LateralExt: PgAstHost {
    type Slot: Copy;
    fn slot_node(&self, at: Self::Slot) -> Result<Self::Node, Self::Error>;
    fn join_slots(&self, join: Self::Node) -> Result<(Self::Slot, Self::Slot), Self::Error>;
    fn item_slot(&self, list: Self::Node, index: i32) -> Result<Self::Slot, Self::Error>;
    fn write_slot(&self, at: Self::Slot, node: Self::Node) -> Result<(), Self::Error>;
    fn limit_is_one(&self, query: Self::Node) -> Result<bool, Self::Error>;
    fn raising_walk(&self, query: Self::Node, jrti: i32, rti: i32, raising: &[i32]) -> Result<bool, Self::Error>;
    fn apply_inline(&self, site: InlineSite<Self::Node, Self::Slot>, raising: &[i32]) -> Result<(), Self::Error>;
    /// Whether the dimension mapping may be inlined; `Some(true)` for the `each` forms.
    fn mapping_check(
        &self,
        query: Self::Node,
        sub: Self::Node,
        rti: i32,
        dim_rte: Self::Node,
        function: Self::Node,
        argument: Self::Node,
    ) -> Result<Option<bool>, Self::Error>;
    fn apply_mapping(
        &self,
        query: Self::Node,
        at: Self::Slot,
        rti: i32,
        outer: Self::Node,
        sub: Self::Node,
    ) -> Result<(), Self::Error>;
    /// The argument of a single-array `unnest`.
    fn unnest_argument(&self, function: Self::Node) -> Result<Option<Self::Node>, Self::Error>;
    fn apply_place_dimension(
        &self,
        site: UnnestMove<Self::Node, Self::Slot>,
        crossed: &[i32],
    ) -> Result<(), Self::Error>;
    fn prune_blocked(
        &self,
        query: Self::Node,
        join: Self::Node,
        rti: i32,
        quals: Self::Node,
        sub: Self::Node,
        around: &[i32],
    ) -> Result<bool, Self::Error>;
    fn set_join_inner(&self, query: Self::Node, jrti: i32) -> Result<(), Self::Error>;
    fn collect_sublinks(&self, query: Self::Node, drop_level: bool) -> Result<Self::Node, Self::Error>;
    fn columns_read_whole(&self, query: Self::Node, jrti: i32, rti: i32) -> Result<bool, Self::Error>;
}

fn on_true<H: PgAstHost>(h: &mut H, quals: H::Node) -> Result<bool, H::Error> {
    Ok(quals.is_null() || (h.tag(quals)? == TAG_CONST && h.ast().const_fields(quals)?.is_true))
}

fn on_every_row<H: PgAstHost>(h: &mut H, jk: u32, quals: H::Node) -> Result<bool, H::Error> {
    Ok(jk != JOIN_KIND_LEFT || on_true(h, quals)?)
}

fn one_row_query<H: LateralExt>(h: &mut H, sq: H::Node) -> Result<bool, H::Error> {
    if sq.is_null() {
        return Ok(false);
    }
    let qi = h.qinfo(sq)?;
    let vol = h.ast().volatile(sq)?;
    if !is_one_row_shape(qi.flags, vol) {
        return Ok(false);
    }
    h.limit_is_one(sq)
}

fn fromless_row<H: LateralExt>(h: &mut H, rte: H::Node) -> Result<bool, H::Error> {
    let ri = h.ast().rte_fields(rte)?;
    if (ri.flags & 0xF) != RK_SUBQUERY || ri.payload.is_null() {
        return Ok(false);
    }
    let s = ri.payload;
    let sqi = h.qinfo(s)?;
    let sjq = if sqi.jointree.is_null() { H::Node::default() } else { h.ast().from_fields(sqi.jointree)?.quals };
    if !is_fromless_row(true, true, sqi.flags, false) {
        return Ok(false);
    }
    let orow = one_row_query(h, s)?;
    let qraise = !sjq.is_null() && h.ast().may_raise(sjq)?;
    Ok(is_fromless_row(true, orow, sqi.flags, qraise))
}

fn function_rows<H: PgAstHost>(h: &mut H, rte: H::Node) -> Result<bool, H::Error> {
    let ri = h.ast().rte_fields(rte)?;
    let k = ri.flags & 0xF;
    if k == RK_FUNCTION {
        return Ok(true);
    }
    if k != RK_SUBQUERY || ri.payload.is_null() {
        return Ok(false);
    }
    let sqi = h.qinfo(ri.payload)?;
    Ok(is_function_rows(false, true, sqi.flags))
}

fn table_rows<H: PgAstHost>(
    h: &mut H,
    q: H::Node,
    mut n: H::Node,
    items: &mut BTreeSet<i32>,
) -> Result<bool, H::Error> {
    loop {
        let t = h.tag(n)?;
        if t == TAG_REF {
            let rti = h.ast().range_ref(n)?;
            let Some(ri) = h.rt_fetch(q, rti)? else {
                return Ok(false);
            };
            return Ok((ri.flags & 0xF) == RK_RELATION);
        }
        if t != TAG_JOIN {
            return Ok(false);
        }
        let jf = h.ast().join_fields(n)?;
        if u32::from(jf.kind) != JOIN_KIND_LEFT || h.tag(jf.rarg)? != TAG_REF {
            return Ok(false);
        }
        let rrti = h.ast().range_ref(jf.rarg)?;
        let Some(ri) = h.rt_fetch(q, rrti)? else {
            return Ok(false);
        };
        if !function_rows(h, ri.node)? {
            return Ok(false);
        }
        items.insert(rrti);
        let jrti = h.ast().join_alias(n)?.rtindex as i32;
        if jrti != 0 {
            items.insert(jrti);
        }
        n = jf.larg;
    }
}

fn raising_inline_ok<H: LateralExt>(
    h: &mut H,
    q: H::Node,
    rti: i32,
    jrti: i32,
    raising: &[i32],
    j: H::Node,
) -> Result<bool, H::Error> {
    if raising.is_empty() {
        return Ok(true);
    }
    let qi = h.qinfo(q)?;
    let jt = h.ast().from_fields(qi.jointree)?;
    let jf = h.ast().join_fields(j)?;
    if h.list_single(jt.list)? != Some(j)
        || (qi.flags & (QF_HAS_AGGS | QF_GROUP)) == 0
        || (qi.flags & (QF_WINDOW | QF_TARGET_SRFS | QF_GSETS)) != 0
        || h.ast().has_sublink(jt.quals)?
        || h.ast().has_sublink(jf.quals)?
    {
        return Ok(false);
    }
    let mut items = BTreeSet::new();
    if !table_rows(h, q, jf.larg, &mut items)? {
        return Ok(false);
    }
    let qvars = h.ast().pull_varnos(jt.quals)?;
    let jvars = h.ast().pull_varnos(jf.quals)?;
    let mut conflict = h.bms_has(qvars, rti)?
        || h.bms_has(jvars, rti)?
        || (jrti != 0 && (h.bms_has(qvars, jrti)? || h.bms_has(jvars, jrti)?));
    if !conflict {
        for &it in &items {
            if h.bms_has(qvars, it)? || h.bms_has(jvars, it)? {
                conflict = true;
                break;
            }
        }
    }
    h.bms_free(qvars)?;
    h.bms_free(jvars)?;
    if conflict {
        return Ok(false);
    }
    h.raising_walk(q, jrti, rti, raising)
}

/// Safe-Rust implementation of `sift_agg_lateral_raising_ok`.
pub fn run_lateral_raising_ok<H: LateralExt>(
    h: &mut H,
    q: H::Node,
    rti: i32,
    raising: &[i32],
) -> Result<bool, H::Error> {
    if raising.is_empty() {
        return Ok(true);
    }
    let qi = h.qinfo(q)?;
    let fl = h.ast().from_fields(qi.jointree)?.list;
    let Some(j) = h.list_single(fl)? else {
        return Ok(false);
    };
    if h.tag(j)? != TAG_JOIN {
        return Ok(false);
    }
    let jf = h.ast().join_fields(j)?;
    let jk = u32::from(jf.kind);
    if (jk != JOIN_KIND_INNER && jk != JOIN_KIND_LEFT)
        || !on_every_row(h, jk, jf.quals)?
        || h.tag(jf.rarg)? != TAG_REF
        || h.ast().range_ref(jf.rarg)? != rti
    {
        return Ok(false);
    }
    let jrti = h.ast().join_alias(j)?.rtindex as i32;
    raising_inline_ok(h, q, rti, jrti, raising, j)
}

fn raising_lookup<H: LateralExt>(h: &mut H, rte: H::Node) -> Result<Option<Vec<i32>>, H::Error> {
    let ri = h.ast().rte_fields(rte)?;
    if (ri.flags & 0xF) != RK_SUBQUERY || ri.payload.is_null() {
        return Ok(None);
    }
    let s = ri.payload;
    let sqi = h.qinfo(s)?;
    if !is_raising_lookup_shape(true, true, sqi.flags) || !one_row_query(h, s)? {
        return Ok(None);
    }
    let mut raising = Vec::new();
    for te in h.list_items(sqi.tlist)? {
        let tf = h.ast().target_fields(te)?;
        if !tf.resjunk && h.ast().may_raise(tf.expr)? {
            if tf.sortgroupref != 0 {
                return Ok(None);
            }
            raising.push(i32::from(tf.resno));
        }
    }
    Ok((!raising.is_empty()).then_some(raising))
}

fn inline_in<H: LateralExt>(h: &mut H, q: H::Node, at: H::Slot) -> Result<bool, H::Error> {
    let node = h.slot_node(at)?;
    if h.tag(node)? != TAG_JOIN {
        return Ok(false);
    }
    let jf = h.ast().join_fields(node)?;
    let jk = u32::from(jf.kind);
    if jk != JOIN_KIND_INNER && jk != JOIN_KIND_LEFT {
        return Ok(false);
    }
    let (lslot, rslot) = h.join_slots(node)?;
    if inline_in(h, q, lslot)? || (jk == JOIN_KIND_INNER && inline_in(h, q, rslot)?) {
        return Ok(true);
    }
    if h.tag(jf.rarg)? != TAG_REF {
        return Ok(false);
    }
    let rti = h.ast().range_ref(jf.rarg)?;
    let Some(ri) = h.rt_fetch(q, rti)? else {
        return Ok(false);
    };
    let jrti = h.ast().join_alias(node)?.rtindex as i32;
    let is_fromless = fromless_row(h, ri.node)?;
    let mut raising = Vec::new();
    if !is_fromless {
        let Some(r) = raising_lookup(h, ri.node)? else {
            return Ok(false);
        };
        raising = r;
    }
    if !on_every_row(h, jk, jf.quals)? {
        return Ok(false);
    }
    if is_fromless {
        let stl = h.qinfo(ri.payload)?.tlist;
        for te in h.list_items(stl)? {
            let tf = h.ast().target_fields(te)?;
            if h.ast().may_raise(tf.expr)? {
                raising.push(i32::from(tf.resno));
            }
        }
    }
    if h.columns_read_whole(q, jrti, rti)? {
        return Ok(false);
    }
    if !raising_inline_ok(h, q, rti, jrti, &raising, node)? {
        return Ok(false);
    }
    h.apply_inline(InlineSite { query: q, at, rti, join: node, rte: ri.node, fromless: is_fromless }, &raising)?;
    Ok(true)
}

fn repeat_from_slots<H: LateralExt>(
    h: &mut H,
    jt: H::Node,
    mut step: impl FnMut(&mut H, H::Slot) -> Result<bool, H::Error>,
) -> Result<bool, H::Error> {
    let fl = h.ast().from_fields(jt)?.list;
    let n = h.list_len(fl)?;
    let mut found = false;
    for i in 0..n {
        let slot = h.item_slot(fl, i)?;
        while step(h, slot)? {
            found = true;
        }
    }
    Ok(found)
}

fn find_join_member<H: LateralExt>(
    h: &mut H,
    at: H::Slot,
    rti: i32,
    allow_left: bool,
    mut crossed: Option<&mut BTreeSet<i32>>,
) -> Result<Option<H::Slot>, H::Error> {
    let node = h.slot_node(at)?;
    let t = h.tag(node)?;
    if t == TAG_REF {
        return Ok((h.ast().range_ref(node)? == rti).then_some(at));
    }
    if t != TAG_JOIN {
        return Ok(None);
    }
    let jf = h.ast().join_fields(node)?;
    let jf2 = h.ast().join_alias(node)?;
    let jk = u32::from(jf.kind);
    let jk_ok = jk == JOIN_KIND_INNER || (allow_left && jk == JOIN_KIND_LEFT);
    if !jk_ok || !jf2.unaliased {
        return Ok(None);
    }
    let (ls, rs) = h.join_slots(node)?;
    let lm = find_join_member(h, ls, rti, allow_left, crossed.as_deref_mut())?;
    if lm.is_some() {
        return Ok(lm);
    }
    let rm = find_join_member(h, rs, rti, allow_left, crossed.as_deref_mut())?;
    if rm.is_some()
        && allow_left
        && jk == JOIN_KIND_LEFT
        && jf2.rtindex != 0
        && let Some(cr) = crossed
    {
        cr.insert(jf2.rtindex as i32);
    }
    Ok(rm)
}

/// Safe-Rust implementation of `sift_agg_inline_laterals`.
pub fn run_inline_laterals<H: LateralExt>(h: &mut H, q: H::Node) -> Result<bool, H::Error> {
    let qi = h.qinfo(q)?;
    if (qi.flags & QF_SELECT) == 0 || (qi.flags & (QF_ROWMARKS | QF_SETOP)) != 0 {
        return Ok(false);
    }
    repeat_from_slots(h, qi.jointree, |h, slot| inline_in(h, q, slot))
}

fn reads_table_column<H: PgAstHost>(h: &mut H, stack: &[H::Node], v: H::Node) -> Result<bool, H::Error> {
    let q = stack[0];
    let vf = h.ast().var_fields(v)?;
    let varno = vf.varno as i32;
    let attno = i32::from(vf.attno);
    let Some(ri) = h.rt_fetch(q, varno)? else {
        return Ok(false);
    };
    let k = ri.flags & 0xF;
    if k == RK_RELATION {
        return Ok(true);
    }
    if k != RK_CTE {
        return Ok(false);
    }
    let Some((body, sub_stack)) = run_rte_subquery(h, q, stack, varno, true)? else {
        return Ok(false);
    };
    let bqi = h.qinfo(body)?;
    if !is_plain_rows(bqi.flags) || attno <= 0 {
        return Ok(false);
    }
    let te = h.ast().get_tle(bqi.tlist, attno as u64)?;
    if te.is_null() {
        return Ok(false);
    }
    let expr = h.ast().target_fields(te)?.expr;
    if h.tag(expr)? != TAG_VAR || h.ast().var_fields(expr)?.levelsup != 0 {
        return Ok(false);
    }
    reads_table_column(h, &sub_stack, expr)
}

fn elem_null_fails_on<H: PgAstHost>(h: &mut H, quals: H::Node, elem_rti: i32) -> Result<bool, H::Error> {
    if quals.is_null() {
        return Ok(false);
    }
    let conjs = h.ast().ands_implicit(quals)?;
    for c in h.list_items(conjs)? {
        if !h.ast().nonstrict(c)? {
            let vnos = h.ast().pull_varnos(c)?;
            let has = h.bms_has(vnos, elem_rti)?;
            h.bms_free(vnos)?;
            if has {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

fn expr_null_without_elem<H: PgAstHost>(h: &mut H, e: H::Node, elem_rti: i32, dim_rti: i32) -> Result<bool, H::Error> {
    if h.tag(e)? == TAG_VAR {
        let vf = h.ast().var_fields(e)?;
        let vn = vf.varno as i32;
        return Ok(vf.levelsup == 0 && (vn == elem_rti || vn == dim_rti));
    }
    if h.ast().nonstrict(e)? {
        return Ok(false);
    }
    let rels = h.ast().pull_varnos(e)?;
    let ok = h.bms_has(rels, elem_rti)? || h.bms_has(rels, dim_rti)?;
    h.bms_free(rels)?;
    Ok(ok)
}

fn inline_mapping_at<H: LateralExt>(h: &mut H, stack: &[H::Node], at: H::Slot) -> Result<bool, H::Error> {
    let q = stack[0];
    let outer = h.slot_node(at)?;
    if h.tag(outer)? != TAG_JOIN {
        return Ok(false);
    }
    let ojf = h.ast().join_fields(outer)?;
    let ojk = u32::from(ojf.kind);
    let (ols, ors) = h.join_slots(outer)?;
    if ((ojk == JOIN_KIND_INNER || ojk == JOIN_KIND_LEFT) && inline_mapping_at(h, stack, ols)?)
        || (ojk == JOIN_KIND_INNER && inline_mapping_at(h, stack, ors)?)
    {
        return Ok(true);
    }
    if (ojk != JOIN_KIND_INNER && ojk != JOIN_KIND_LEFT) || !on_true(h, ojf.quals)? || h.tag(ojf.rarg)? != TAG_REF {
        return Ok(false);
    }
    let rti = h.ast().range_ref(ojf.rarg)?;
    let Some(ri) = h.rt_fetch(q, rti)? else {
        return Ok(false);
    };
    if (ri.flags & 0xF) != RK_SUBQUERY || (ri.flags & RF_LATERAL) == 0 || (ri.flags & RF_SEC_BARRIER) != 0 {
        return Ok(false);
    }
    let s = ri.payload;
    let sqi = h.qinfo(s)?;
    if !mapping_subquery_shape_ok(sqi.flags) {
        return Ok(false);
    }
    let sfl = h.ast().from_fields(sqi.jointree)?.list;
    let map = h.list_nth(sfl, 0)?;
    let mjf = h.ast().join_fields(map)?;
    if u32::from(mjf.kind) != JOIN_KIND_LEFT || h.tag(mjf.larg)? != TAG_REF || h.tag(mjf.rarg)? != TAG_REF {
        return Ok(false);
    }
    let elem_rti = h.ast().range_ref(mjf.larg)?;
    let dim_rti = h.ast().range_ref(mjf.rarg)?;
    let (Some(eri), Some(dri)) = (h.rt_fetch(s, elem_rti)?, h.rt_fetch(s, dim_rti)?) else {
        return Ok(false);
    };
    if (eri.flags & 0xF) != RK_FUNCTION || h.list_len(eri.payload)? != 1 || (dri.flags & 0xF) != RK_RELATION {
        return Ok(false);
    }
    if ojk == JOIN_KIND_LEFT && !elem_null_fails_on(h, mjf.quals, elem_rti)? {
        return Ok(false);
    }
    let rtf = h.list_nth(eri.payload, 0)?;
    let fe = h.ast().range_function(rtf)?;
    if h.tag(fe)? != TAG_FUNC {
        return Ok(false);
    }
    let fargs = h.ast().function_fields(fe)?.args;
    let Some(arg0) = h.list_single(fargs)? else {
        return Ok(false);
    };
    let lv0 = h.ast().vars_lvl(arg0, 0)?;
    let lv1 = h.ast().vars_lvl(arg0, 1)?;
    let doc_opt = if lv0.is_null() { h.list_single(lv1)? } else { None };
    h.list_free(lv0)?;
    h.list_free(lv1)?;
    let Some(doc) = doc_opt else {
        return Ok(false);
    };
    let Some(is_each) = h.mapping_check(q, s, rti, dri.node, rtf, arg0)? else {
        return Ok(false);
    };
    if ojk == JOIN_KIND_LEFT && !is_each {
        for te in h.list_items(sqi.tlist)? {
            let expr = h.ast().target_fields(te)?.expr;
            if !expr_null_without_elem(h, expr, elem_rti, dim_rti)? {
                return Ok(false);
            }
        }
    }
    let doc_varno = h.ast().var_fields(doc)?.varno as i32;
    if !reads_table_column(h, stack, doc)?
        || find_join_member(h, ols, doc_varno, false, None)?.is_none()
        || h.ast().volatile(s)?
        || h.ast().may_raise(sqi.tlist)?
    {
        return Ok(false);
    }
    let jrti = h.ast().join_alias(outer)?.rtindex as i32;
    if h.columns_read_whole(q, jrti, rti)? {
        return Ok(false);
    }
    h.apply_mapping(q, at, rti, outer, s)?;
    Ok(true)
}

fn walk_child_queries<H: LateralExt>(
    h: &mut H,
    q: H::Node,
    (qi, qi2): (&sift_plan_ir::query::records::QueryHead<H::Node>, &sift_plan_ir::query::records::QueryTail<H::Node>),
    (skip_setop_rtable, check_sublinks_flag, sublinks_in_tlist): (bool, bool, bool),
    mut visit: impl FnMut(&mut H, H::Node) -> Result<(), H::Error>,
) -> Result<(), H::Error> {
    for cte in h.list_items(qi2.ctes)? {
        let cq = h.ast().cte_fields(cte, H::Node::default())?.query;
        if !cq.is_null() {
            visit(h, cq)?;
        }
    }
    if !skip_setop_rtable || qi2.setops.is_null() {
        for rte in h.list_items(qi.rtable)? {
            let ri = h.ast().rte_fields(rte)?;
            if (ri.flags & 0xF) == RK_SUBQUERY
                && (!skip_setop_rtable || (ri.flags & RF_SEC_BARRIER) == 0)
                && !ri.payload.is_null()
            {
                visit(h, ri.payload)?;
            }
        }
    }
    if !check_sublinks_flag || (qi.flags & QF_SUBLINKS) != 0 {
        let sls = h.collect_sublinks(q, sublinks_in_tlist)?;
        for item in h.list_items(sls)? {
            visit(h, item)?;
        }
        h.list_free(sls)?;
    }
    Ok(())
}

fn walk_mappings<H: LateralExt>(h: &mut H, stack: &mut Vec<H::Node>, q: H::Node) -> Result<bool, H::Error> {
    let mut found = false;
    stack.insert(0, q);
    let qi = h.qinfo(q)?;
    let qi2 = h.qinfo2(q)?;
    walk_child_queries(h, q, (&qi, &qi2), (false, false, false), |h, child| {
        found |= walk_mappings(h, stack, child)?;
        Ok(())
    })?;
    if is_joined_rows(qi.flags) && !qi.jointree.is_null() {
        let fl = h.ast().from_fields(qi.jointree)?.list;
        if h.list_len(fl)? == 1 {
            let slot = h.item_slot(fl, 0)?;
            found |= inline_mapping_at(h, stack, slot)?;
        }
    }
    stack.remove(0);
    Ok(found)
}

/// Safe-Rust implementation of `sift_agg_inline_mappings`.
pub fn run_inline_mappings<H: LateralExt>(h: &mut H, q: H::Node) -> Result<bool, H::Error> {
    let qi = h.qinfo(q)?;
    if (qi.flags & QF_SELECT) == 0 || (qi.flags & QF_ROWMARKS) != 0 {
        return Ok(false);
    }
    let mut stack = Vec::new();
    walk_mappings(h, &mut stack, q)
}

fn only_dim_and_laterals<H: PgAstHost>(h: &mut H, q: H::Node, n: H::Node, dim_rti: i32) -> Result<bool, H::Error> {
    let t = h.tag(n)?;
    if t == TAG_REF {
        let rti = h.ast().range_ref(n)?;
        if rti == dim_rti {
            return Ok(true);
        }
        let Some(ri) = h.rt_fetch(q, rti)? else {
            return Ok(false);
        };
        return Ok((ri.flags & 0xF) == RK_FUNCTION && (ri.flags & RF_LATERAL) != 0);
    }
    if t != TAG_JOIN {
        return Ok(false);
    }
    let jf = h.ast().join_fields(n)?;
    Ok(only_dim_and_laterals(h, q, jf.larg, dim_rti)? && only_dim_and_laterals(h, q, jf.rarg, dim_rti)?)
}

fn place_dimension_unnest<H: LateralExt>(h: &mut H, q: H::Node, at: H::Slot) -> Result<bool, H::Error> {
    let j = h.slot_node(at)?;
    if h.tag(j)? != TAG_JOIN {
        return Ok(false);
    }
    let jf = h.ast().join_fields(j)?;
    let jk = u32::from(jf.kind);
    let (ls, rs) = h.join_slots(j)?;
    if (jk == JOIN_KIND_INNER || jk == JOIN_KIND_LEFT)
        && (place_dimension_unnest(h, q, ls)? || (jk == JOIN_KIND_INNER && place_dimension_unnest(h, q, rs)?))
    {
        return Ok(true);
    }
    let jf2 = h.ast().join_alias(j)?;
    if jk != JOIN_KIND_LEFT
        || !jf2.unaliased
        || !on_every_row(h, jk, jf.quals)?
        || h.tag(jf.larg)? != TAG_JOIN
        || h.tag(jf.rarg)? != TAG_REF
    {
        return Ok(false);
    }
    let urti = h.ast().range_ref(jf.rarg)?;
    let Some(ri) = h.rt_fetch(q, urti)? else {
        return Ok(false);
    };
    if (ri.flags & 0xF) != RK_FUNCTION || (ri.flags & RF_LATERAL) == 0 {
        return Ok(false);
    }
    let Some(rtf) = h.list_single(ri.payload)? else {
        return Ok(false);
    };
    let Some(arr) = h.unnest_argument(rtf)? else {
        return Ok(false);
    };
    if h.tag(arr)? != TAG_VAR {
        return Ok(false);
    }
    let vf = h.ast().var_fields(arr)?;
    let dim_rti = vf.varno as i32;
    if vf.levelsup != 0 {
        return Ok(false);
    }
    let Some(dri) = h.rt_fetch(q, dim_rti)? else {
        return Ok(false);
    };
    if (dri.flags & 0xF) != RK_RELATION || only_dim_and_laterals(h, q, jf.larg, dim_rti)? {
        return Ok(false);
    }
    let mut crossed = BTreeSet::new();
    let Some(member) = find_join_member(h, ls, dim_rti, true, Some(&mut crossed))? else {
        return Ok(false);
    };
    if h.ast().volatile(q)? {
        return Ok(false);
    }
    // Check array->varnullingrels subset of crossed
    let mut x = -1i32;
    if !vf.nullingrels.is_null() {
        loop {
            let nxt = h.ast().bitmap_next(vf.nullingrels, x)?;
            if nxt < 0 {
                break;
            }
            if !crossed.contains(&nxt) {
                return Ok(false);
            }
            x = nxt;
        }
    }
    let cr_vec: Vec<i32> = crossed.into_iter().collect();
    h.apply_place_dimension(UnnestMove { query: q, at, urti, join: j, member, array: arr }, &cr_vec)?;
    Ok(true)
}

/// Safe-Rust implementation of `sift_agg_place_dimension_unnests`.
pub fn run_place_dimension_unnests<H: LateralExt>(h: &mut H, q: H::Node) -> Result<bool, H::Error> {
    let qi = h.qinfo(q)?;
    if (qi.flags & QF_SELECT) == 0 || (qi.flags & QF_ROWMARKS) != 0 || (qi.flags & (QF_HAS_AGGS | QF_GROUP)) == 0 {
        return Ok(false);
    }
    repeat_from_slots(h, qi.jointree, |h, slot| place_dimension_unnest(h, q, slot))
}

fn drop_in<H: LateralExt>(h: &mut H, q: H::Node, jt: H::Node, around: &BTreeSet<i32>) -> Result<H::Node, H::Error> {
    let t = h.tag(jt)?;
    if t == TAG_FROM {
        let fl = h.ast().from_fields(jt)?.list;
        let n = h.list_len(fl)?;
        for i in 0..n {
            let slot = h.item_slot(fl, i)?;
            let cur = h.slot_node(slot)?;
            let next = drop_in(h, q, cur, around)?;
            if next != cur {
                h.write_slot(slot, next)?;
            }
        }
        return Ok(jt);
    }
    if t != TAG_JOIN {
        return Ok(jt);
    }
    let jrti = h.ast().join_alias(jt)?.rtindex as i32;
    let mut inner = around.clone();
    if jrti != 0 {
        inner.insert(jrti);
    }
    let (ls, rs) = h.join_slots(jt)?;
    let lcur = h.slot_node(ls)?;
    let lnew = drop_in(h, q, lcur, &inner)?;
    if lnew != lcur {
        h.write_slot(ls, lnew)?;
    }
    let rcur = h.slot_node(rs)?;
    let rnew = drop_in(h, q, rcur, &inner)?;
    if rnew != rcur {
        h.write_slot(rs, rnew)?;
    }
    let jf = h.ast().join_fields(jt)?;
    if u32::from(jf.kind) != JOIN_KIND_LEFT || h.tag(jf.rarg)? != TAG_REF {
        return Ok(jt);
    }
    let rti = h.ast().range_ref(jf.rarg)?;
    let Some(ri) = h.rt_fetch(q, rti)? else {
        return Ok(jt);
    };
    if (ri.flags & 0xF) != RK_SUBQUERY || !one_row_query(h, ri.payload)? || h.ast().volatile(jf.quals)? {
        return Ok(jt);
    }
    let ar: Vec<i32> = around.iter().copied().collect();
    if h.prune_blocked(q, jt, rti, jf.quals, ri.payload, &ar)? {
        return Ok(jt);
    }
    if jrti != 0 {
        h.set_join_inner(q, jrti)?;
    }
    Ok(jf.larg)
}

/// Safe-Rust implementation of `sift_agg_drop_unused_laterals`.
pub fn run_drop_level<H: LateralExt>(h: &mut H, q: H::Node) -> Result<(), H::Error> {
    if q.is_null() {
        return Ok(());
    }
    let qi = h.qinfo(q)?;
    let qi2 = h.qinfo2(q)?;
    if (qi.flags & QF_SELECT) == 0 || (qi.flags & QF_ROWMARKS) != 0 {
        return Ok(());
    }
    walk_child_queries(h, q, (&qi, &qi2), (true, true, true), run_drop_level)?;
    let empty = BTreeSet::new();
    let _ = drop_in(h, q, qi.jointree, &empty)?;
    Ok(())
}
