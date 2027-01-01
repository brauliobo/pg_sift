//! Safe-Rust rewrite engine for `src/agg/plan/pk_strip.c`:
//! strips 1:1 FK-verified PK/UNIQUE entity tables from inner-join clusters and
//! nulls unread columns of inlined CTEs so parent entity tables become strippable.

use std::collections::BTreeSet;

use sift_plan_ir::query::reader::NodeReader;
use sift_plan_ir::query::records::{Handle, RteHead};

use super::{
    NT_CONST, NT_FROM, NT_JOIN, NT_OP, NT_REF, NT_VAR, QF_HAS_ROWMARKS, QF_HAS_SETOPS, QF_HAS_SUBLINKS, QF_SELECT,
    RTE_F_HAS_SEC, RTE_F_LATERAL, RTE_F_SEC_BARRIER, RTE_F_SELF_REF, RTE_K_CTE, RTE_K_RELATION, RTE_K_SUBQUERY,
};

/// A foreign key that must join the anchor column to the entity's unique column.
#[derive(Clone, Copy, Debug)]
pub struct ForeignKey {
    pub anchor_relid: u32,
    pub entity_relid: u32,
    pub anchor_att: i16,
    pub entity_att: i16,
    pub opno: u32,
    pub coll: u32,
    pub opfamily: u32,
    pub key_coll: u32,
}

/// The entity relation a strip removes, and what stands for its key column.
#[derive(Clone, Copy, Debug)]
pub struct Strip<N> {
    pub rti: u32,
    pub att: i16,
    pub collapsed_jrti: u32,
    pub replacement: N,
    pub need_not_null: bool,
}

/// The catalog proofs and tree edits the strip needs from the host.
pub trait PkHost: NodeReader {
    /// The queries directly under `q`, or only those outside its range table and CTEs.
    fn subqueries(&self, q: Self::Node, outside_range_table: bool) -> Result<Self::Node, Self::Error>;
    /// The collation of a strict equality of two columns of one type.
    fn join_eq_collation(&self, qual: Self::Node) -> Result<Option<u32>, Self::Error>;
    fn entity_relation(&self, rte: Self::Node, anchor: bool) -> Result<Option<u32>, Self::Error>;
    /// The one column of relation `rti` that `q` reads.
    fn single_used_column(&self, q: Self::Node, rti: u32) -> Result<Option<i16>, Self::Error>;
    /// The operator family and collation of the unique key on the column.
    fn unique_key(&self, relid: u32, att: i16) -> Result<Option<(u32, u32)>, Self::Error>;
    /// Whether the foreign key holds; `Some(true)` when the anchor column is `NOT NULL`.
    fn foreign_key(&self, key: ForeignKey) -> Result<Option<bool>, Self::Error>;
    fn set_from(&self, from: Self::Node, items: &[Self::Node], quals: &[Self::Node]) -> Result<(), Self::Error>;
    fn set_join_arms(&self, join: Self::Node, larg: Self::Node, rarg: Self::Node) -> Result<(), Self::Error>;
    fn set_join_quals(&self, join: Self::Node, quals: &[Self::Node]) -> Result<(), Self::Error>;
    fn set_join_left(&self, join: Self::Node, larg: Self::Node) -> Result<(), Self::Error>;
    fn finish_strip(&self, q: Self::Node, jointree: Self::Node, strip: Strip<Self::Node>) -> Result<(), Self::Error>;
    /// Whether every column of `cte` is read, and the read ones as a bitmap.
    fn cte_reads(&self, owner: Self::Node, cte: Self::Node) -> Result<(bool, Self::Node), Self::Error>;
    /// Whether PostgreSQL may inline the CTE, its query and its reference count.
    fn cte_inlining(&self, cte: Self::Node) -> Result<(bool, Self::Node, i64), Self::Error>;
    /// The CTE range entries under `root`, each with its query depth.
    fn cte_range_entries(&self, root: Self::Node, depth: u32) -> Result<Vec<(Self::Node, u32)>, Self::Error>;
    fn returns_set(&self, target: Self::Node) -> Result<bool, Self::Error>;
    fn null_target(&self, target: Self::Node) -> Result<(), Self::Error>;
}

fn tag<H: PkHost>(host: &H, n: H::Node) -> Result<u64, H::Error> {
    Ok(host.node_info(n, false)?.tag)
}

fn items<H: PkHost>(host: &H, list: H::Node) -> Result<Vec<H::Node>, H::Error> {
    let n = if list.is_null() { 0 } else { host.len(list)? };
    (0..n).map(|i| host.nth(list, i)).collect()
}

fn implicit_quals<H: PkHost>(host: &H, quals: H::Node) -> Result<Vec<H::Node>, H::Error> {
    if quals.is_null() {
        return Ok(Vec::new());
    }
    items(host, host.ands_implicit(quals)?)
}

fn range_entry<H: PkHost>(host: &H, rtable: H::Node, rti: u32) -> Result<Option<RteHead<H::Node>>, H::Error> {
    if rti == 0 {
        return Ok(None);
    }
    match items(host, rtable)?.get(rti as usize - 1) {
        Some(&rte) => Ok(Some(host.rte_fields(rte)?)),
        None => Ok(None),
    }
}

struct InnerCluster<N> {
    rtis: BTreeSet<u32>,
    quals: Vec<N>,
}

struct BridgeEq<N> {
    qual: N,
    anchor_var: N,
    anchor_rti: u32,
    anchor_att: i16,
    opno: u32,
    coll: u32,
}

fn collect_clusters<H: PkHost>(
    host: &H,
    jt: H::Node,
    cur: &mut InnerCluster<H::Node>,
    clusters: &mut Vec<InnerCluster<H::Node>>,
) -> Result<(), H::Error> {
    if jt.is_null() {
        return Ok(());
    }
    match tag(host, jt)? {
        NT_REF => {
            cur.rtis.insert(host.range_ref(jt)? as u32);
        }
        NT_FROM => {
            let from = host.from_fields(jt)?;
            for item in items(host, from.list)? {
                collect_clusters(host, item, cur, clusters)?;
            }
            cur.quals.extend(implicit_quals(host, from.quals)?);
        }
        NT_JOIN => {
            let jh = host.join_fields(jt)?;
            if jh.kind == 0 {
                // JOIN_INNER
                collect_clusters(host, jh.larg, cur, clusters)?;
                collect_clusters(host, jh.rarg, cur, clusters)?;
                cur.quals.extend(implicit_quals(host, jh.quals)?);
            } else if jh.kind == 1 {
                // JOIN_LEFT
                let mut sub = InnerCluster { rtis: BTreeSet::new(), quals: Vec::new() };
                collect_clusters(host, jh.larg, &mut sub, clusters)?;
                if !sub.rtis.is_empty() {
                    clusters.push(sub);
                }
            }
        }
        _ => {}
    }
    Ok(())
}

fn match_bridge_eq<H: PkHost>(
    host: &H,
    c: H::Node,
    e_rti: u32,
    e_att: i16,
    cluster_rtis: &BTreeSet<u32>,
) -> Result<Option<BridgeEq<H::Node>>, H::Error> {
    if tag(host, c)? != NT_OP {
        return Ok(None);
    }
    let op = host.operator_fields(c)?;
    let &[l, r] = items(host, op.args)?.as_slice() else {
        return Ok(None);
    };
    if tag(host, l)? != NT_VAR || tag(host, r)? != NT_VAR {
        return Ok(None);
    }
    let lv = host.var_fields(l)?;
    let rv = host.var_fields(r)?;
    if lv.levelsup != 0 || rv.levelsup != 0 || !lv.nullingrels.is_null() || !rv.nullingrels.is_null() {
        return Ok(None);
    }
    let (ovar, anchor_var) = if lv.varno == e_rti && lv.attno == e_att {
        (rv, r)
    } else if rv.varno == e_rti && rv.attno == e_att {
        (lv, l)
    } else {
        return Ok(None);
    };
    if ovar.varno == e_rti || ovar.attno <= 0 || !cluster_rtis.contains(&ovar.varno) {
        return Ok(None);
    }
    let Some(coll) = host.join_eq_collation(c)? else {
        return Ok(None);
    };
    Ok(Some(BridgeEq { qual: c, anchor_var, anchor_rti: ovar.varno, anchor_att: ovar.attno, opno: op.opno, coll }))
}

fn remove_from_jointree<H: PkHost>(
    host: &H,
    jt: H::Node,
    e_rti: u32,
    join_eq: H::Node,
    lifted: &mut Vec<H::Node>,
    removed: &mut bool,
    collapsed_jrti: &mut u32,
) -> Result<H::Node, H::Error> {
    if jt.is_null() {
        return Ok(jt);
    }
    match tag(host, jt)? {
        NT_REF => {
            if host.range_ref(jt)? as u32 == e_rti {
                *removed = true;
                return Ok(H::Node::default());
            }
            Ok(jt)
        }
        NT_FROM => {
            let from = host.from_fields(jt)?;
            let mut newlist = Vec::new();
            let mut newquals = Vec::new();
            for child in items(host, from.list)? {
                let kept = remove_from_jointree(host, child, e_rti, join_eq, &mut newquals, removed, collapsed_jrti)?;
                if !kept.is_null() {
                    newlist.push(kept);
                }
            }
            newquals.extend(implicit_quals(host, from.quals)?.into_iter().filter(|&c| c != join_eq));
            newquals.extend_from_slice(lifted);
            host.set_from(jt, &newlist, &newquals)?;
            Ok(jt)
        }
        NT_JOIN => {
            let jh = host.join_fields(jt)?;
            let mut child_lifted = Vec::new();
            let mut child_removed = false;
            if jh.kind == 0 {
                let nl = remove_from_jointree(
                    host,
                    jh.larg,
                    e_rti,
                    join_eq,
                    &mut child_lifted,
                    &mut child_removed,
                    collapsed_jrti,
                )?;
                let nr = remove_from_jointree(
                    host,
                    jh.rarg,
                    e_rti,
                    join_eq,
                    &mut child_lifted,
                    &mut child_removed,
                    collapsed_jrti,
                )?;
                if child_removed {
                    *removed = true;
                    let mut rem = implicit_quals(host, jh.quals)?;
                    rem.retain(|&c| c != join_eq);
                    rem.extend_from_slice(&child_lifted);
                    if nl.is_null() || nr.is_null() {
                        let jrti = host.join_alias(jt)?.rtindex;
                        if jrti != 0 {
                            *collapsed_jrti = jrti;
                        }
                        lifted.extend_from_slice(&rem);
                        return Ok(if nl.is_null() { nr } else { nl });
                    }
                    host.set_join_arms(jt, nl, nr)?;
                    host.set_join_quals(jt, &rem)?;
                }
                Ok(jt)
            } else if jh.kind == 1 {
                let nl = remove_from_jointree(host, jh.larg, e_rti, join_eq, lifted, removed, collapsed_jrti)?;
                host.set_join_left(jt, nl)?;
                Ok(jt)
            } else {
                Ok(jt)
            }
        }
        _ => Ok(jt),
    }
}

fn fetch_rel_oid<H: PkHost>(host: &H, rtable: H::Node, rti: u32, anchor: bool) -> Result<Option<u32>, H::Error> {
    let Some(head) = range_entry(host, rtable, rti)? else {
        return Ok(None);
    };
    if head.kind != RTE_K_RELATION || (head.flags & (RTE_F_HAS_SEC | RTE_F_LATERAL)) != 0 {
        return Ok(None);
    }
    host.entity_relation(head.node, anchor)
}

fn strip_one_in_query<H: PkHost>(host: &H, q: H::Node) -> Result<bool, H::Error> {
    let qh = host.query_head(q)?;
    let mut top = InnerCluster { rtis: BTreeSet::new(), quals: Vec::new() };
    let mut clusters = Vec::new();
    collect_clusters(host, qh.jointree, &mut top, &mut clusters)?;
    if !top.rtis.is_empty() {
        clusters.insert(0, top);
    }
    for cl in &clusters {
        if cl.rtis.len() < 2 {
            continue;
        }
        for &r in &cl.rtis {
            let Some(e_relid) = fetch_rel_oid(host, qh.rtable, r, false)? else {
                continue;
            };
            let Some(e_att) = host.single_used_column(q, r)? else {
                continue;
            };
            let mut eqs = Vec::new();
            for &c in &cl.quals {
                if let Some(eq) = match_bridge_eq(host, c, r, e_att, &cl.rtis)? {
                    eqs.push(eq);
                }
            }
            if eqs.is_empty() {
                continue;
            }
            let Some((opfamily, key_coll)) = host.unique_key(e_relid, e_att)? else {
                continue;
            };
            for eq in &eqs {
                let Some(a_relid) = fetch_rel_oid(host, qh.rtable, eq.anchor_rti, true)? else {
                    continue;
                };
                let key = ForeignKey {
                    anchor_relid: a_relid,
                    entity_relid: e_relid,
                    anchor_att: eq.anchor_att,
                    entity_att: e_att,
                    opno: eq.opno,
                    coll: eq.coll,
                    opfamily,
                    key_coll,
                };
                let Some(anchor_not_null) = host.foreign_key(key)? else {
                    continue;
                };
                let need_not_null = eqs.len() == 1 && !anchor_not_null;
                let mut lifted = Vec::new();
                let mut removed = false;
                let mut collapsed_jrti = 0u32;
                let new_jt = remove_from_jointree(
                    host,
                    qh.jointree,
                    r,
                    eq.qual,
                    &mut lifted,
                    &mut removed,
                    &mut collapsed_jrti,
                )?;
                let strip = Strip { rti: r, att: e_att, collapsed_jrti, replacement: eq.anchor_var, need_not_null };
                host.finish_strip(q, new_jt, strip)?;
                return Ok(true);
            }
        }
    }
    Ok(false)
}

fn contains_dml<H: PkHost>(host: &H, q: H::Node) -> Result<bool, H::Error> {
    if q.is_null() {
        return Ok(false);
    }
    let qh = host.query_head(q)?;
    if (qh.flags & QF_SELECT) == 0 || (qh.flags & QF_HAS_ROWMARKS) != 0 {
        return Ok(true);
    }
    let ch = host.subqueries(q, false)?;
    let mut bad = false;
    for sub in items(host, ch)? {
        if contains_dml(host, sub)? {
            bad = true;
            break;
        }
    }
    host.free_list(ch)?;
    Ok(bad)
}

fn pg_inlines<H: PkHost>(host: &H, cte: H::Node, qstack: &[H::Node], base: usize) -> Result<bool, H::Error> {
    let (inlines, body, refcount) = host.cte_inlining(cte)?;
    if !inlines {
        return Ok(false);
    }
    if (host.query_head(body)?.flags & QF_SELECT) == 0
        || contains_dml(host, body)?
        || (refcount > 1 && outer_selfref(host, body, qstack, base, 0)?)
        || host.volatile(body)?
    {
        return Ok(false);
    }
    Ok(true)
}

fn outer_selfref<H: PkHost>(
    host: &H,
    root_node: H::Node,
    qstack: &[H::Node],
    base: usize,
    start_depth: u32,
) -> Result<bool, H::Error> {
    for (rte_node, depth) in host.cte_range_entries(root_node, start_depth)? {
        let rte = host.rte_fields(rte_node)?;
        if rte.kind != RTE_K_CTE || rte.ctelevelsup < depth {
            continue;
        }
        if (rte.flags & RTE_F_SELF_REF) != 0 {
            return Ok(true);
        }
        let owner_idx = base + (rte.ctelevelsup - depth) as usize;
        let Some(&owner_q) = qstack.get(owner_idx) else {
            continue;
        };
        let mut read_cte = H::Node::default();
        for c in items(host, host.query_tail(owner_q)?.ctes)? {
            if (host.cte_fields(c, rte_node)?.flags & 8) != 0 {
                read_cte = c;
            }
        }
        if !read_cte.is_null() {
            let (_, body, refcount) = host.cte_inlining(read_cte)?;
            if refcount <= 1
                && pg_inlines(host, read_cte, qstack, owner_idx)?
                && outer_selfref(host, body, qstack, owner_idx, 0)?
            {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

fn null_unread_outputs<H: PkHost>(host: &H, qstack: &[H::Node], cte: H::Node) -> Result<(), H::Error> {
    if !pg_inlines(host, cte, qstack, 0)? {
        return Ok(());
    }
    let body = host.cte_inlining(cte)?.1;
    let bh = host.query_head(body)?;
    if (bh.flags & QF_HAS_SETOPS) != 0 {
        return Ok(());
    }
    let (all, read_bms) = host.cte_reads(qstack[0], cte)?;
    if all {
        return Ok(());
    }
    for tle_node in items(host, bh.tlist)? {
        let tle = host.target_fields(tle_node)?;
        if !tle.resjunk
            && tle.sortgroupref == 0
            && !(!read_bms.is_null() && host.bitmap_has(read_bms, i32::from(tle.resno))?)
            && tag(host, tle.expr)? != NT_CONST
            && !host.volatile(tle.expr)?
            && !host.returns_set(tle_node)?
            && !outer_selfref(host, tle.expr, qstack, 0, 1)?
        {
            host.null_target(tle_node)?;
        }
    }
    host.free_bitmap(read_bms)?;
    Ok(())
}

fn strip_query<H: PkHost>(host: &H, q: H::Node, qstack: &mut Vec<H::Node>) -> Result<bool, H::Error> {
    if q.is_null() {
        return Ok(false);
    }
    let qh = host.query_head(q)?;
    if (qh.flags & QF_SELECT) == 0 || (qh.flags & QF_HAS_ROWMARKS) != 0 {
        return Ok(false);
    }
    qstack.insert(0, q);
    let mut found = false;
    if (qh.flags & QF_HAS_SETOPS) == 0 && !qh.jointree.is_null() {
        while strip_one_in_query(host, q)? {
            found = true;
        }
    }
    for cte in items(host, host.query_tail(q)?.ctes)? {
        null_unread_outputs(host, qstack, cte)?;
        let cq = host.cte_fields(cte, H::Node::default())?.query;
        found |= strip_query(host, cq, qstack)?;
    }
    for entry in items(host, qh.rtable)? {
        let rte = host.rte_fields(entry)?;
        if rte.kind == RTE_K_SUBQUERY && (rte.flags & RTE_F_SEC_BARRIER) == 0 {
            found |= strip_query(host, rte.payload, qstack)?;
        }
    }
    if (qh.flags & QF_HAS_SUBLINKS) != 0 {
        let sqs = host.subqueries(q, true)?;
        for sub in items(host, sqs)? {
            found |= strip_query(host, sub, qstack)?;
        }
        host.free_list(sqs)?;
    }
    qstack.remove(0);
    Ok(found)
}

/// Strips the entity joins of `q` and of the queries under it.
pub fn run_pk_strip<H: PkHost>(host: &H, q: H::Node) -> Result<bool, H::Error> {
    if q.is_null() || (host.query_head(q)?.flags & QF_SELECT) == 0 {
        return Ok(false);
    }
    strip_query(host, q, &mut Vec::new())
}
