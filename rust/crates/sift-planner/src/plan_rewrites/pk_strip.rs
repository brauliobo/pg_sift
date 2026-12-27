//! Safe-Rust rewrite engine for `src/agg/plan/pk_strip.c`:
//! strips 1:1 FK-verified PK/UNIQUE entity tables from inner-join clusters and
//! nulls unread columns of inlined CTEs so parent entity tables become strippable.

use std::collections::BTreeSet;

use super::{
    BR_WALK_COLLECT, NT_CONST, NT_FROM, NT_JOIN, NT_OP, NT_REF, NT_VAR, PlanHost, PlanHostOps,
    QF_HAS_ROWMARKS, QF_HAS_SETOPS, QF_HAS_SUBLINKS, QF_SELECT, RTE_F_HAS_SEC, RTE_F_LATERAL,
    RTE_F_SEC_BARRIER, RTE_F_SELF_REF, RTE_K_CTE, RTE_K_RELATION, RTE_K_SUBQUERY,
};

/// Module-local extension opcodes handled by `src/agg/plan/pk_strip.c`.
pub(crate) const PK_SINGLE_COL: u32 = 400;
pub(crate) const PK_RTE_ENTITY: u32 = 401;
pub(crate) const PK_ACT_VAR_INFO: u32 = 402;
pub(crate) const PK_CHECK_PK: u32 = 403;
pub(crate) const PK_CHECK_FK: u32 = 404;
pub(crate) const PK_SET_FROM: u32 = 405;
pub(crate) const PK_SET_JOIN: u32 = 406;
pub(crate) const PK_REPLACE_AND_FINISH: u32 = 407;
pub(crate) const PK_CTE_READS: u32 = 408;
pub(crate) const PK_CTE_INLINES_META: u32 = 409;
pub(crate) const PK_COLLECT_CTE_RTES: u32 = 410;
pub(crate) const PK_NULL_TLE: u32 = 411;

struct InnerCluster {
    rtis: BTreeSet<u32>,
    quals: Vec<u64>,
}

struct BridgeEq {
    qual: u64,
    anchor_var: u64,
    anchor_rti: u32,
    anchor_att: i16,
    opno: u32,
    coll: u32,
}

fn collect_clusters<H: PlanHost>(
    host: &H,
    jt: u64,
    cur: &mut InnerCluster,
    clusters: &mut Vec<InnerCluster>,
) -> Result<(), H::Error> {
    if jt == 0 {
        return Ok(());
    }
    match host.node_tag(jt)? {
        NT_REF => {
            cur.rtis.insert(host.ref_rtindex(jt)?);
        }
        NT_FROM => {
            let (fl, quals) = host.jointree_from_fields(jt)?;
            let n = host.len_of(fl)?;
            for i in 0..n {
                collect_clusters(host, host.nth_ptr(fl, i)?, cur, clusters)?;
            }
            if quals != 0 {
                let im = host.ands_implicit(quals)?;
                let m = host.len_of(im)?;
                for i in 0..m {
                    cur.quals.push(host.nth_ptr(im, i)?);
                }
            }
        }
        NT_JOIN => {
            let jh = host.join_head(jt)?;
            if jh.kind == 0 {
                // JOIN_INNER
                collect_clusters(host, jh.larg, cur, clusters)?;
                collect_clusters(host, jh.rarg, cur, clusters)?;
                if jh.quals != 0 {
                    let im = host.ands_implicit(jh.quals)?;
                    let m = host.len_of(im)?;
                    for i in 0..m {
                        cur.quals.push(host.nth_ptr(im, i)?);
                    }
                }
            } else if jh.kind == 1 {
                // JOIN_LEFT
                let mut sub = InnerCluster {
                    rtis: BTreeSet::new(),
                    quals: Vec::new(),
                };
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

fn match_bridge_eq<H: PlanHost>(
    host: &H,
    c: u64,
    e_rti: u32,
    e_att: i16,
    cluster_rtis: &BTreeSet<u32>,
) -> Result<Option<BridgeEq>, H::Error> {
    if host.node_tag(c)? != NT_OP {
        return Ok(None);
    }
    let op = host.op_fields(c)?;
    let args = op[0];
    let opno = op[1] as u32;
    if host.len_of(args)? != 2 {
        return Ok(None);
    }
    let l = host.nth_ptr(args, 0)?;
    let r = host.nth_ptr(args, 1)?;
    if host.node_tag(l)? != NT_VAR || host.node_tag(r)? != NT_VAR {
        return Ok(None);
    }
    let lv = host.var_head(l)?;
    let rv = host.var_head(r)?;
    if lv.levelsup != 0 || rv.levelsup != 0 || lv.nullingrels != 0 || rv.nullingrels != 0 {
        return Ok(None);
    }
    let (evar, ovar, ovar_ptr) = if lv.varno == e_rti && lv.attno == e_att {
        (lv, rv, r)
    } else if rv.varno == e_rti && rv.attno == e_att {
        (rv, lv, l)
    } else {
        return Ok(None);
    };
    let _ = evar;
    if ovar.varno == e_rti || ovar.attno <= 0 || !cluster_rtis.contains(&ovar.varno) {
        return Ok(None);
    }
    let info = host.ext0(PK_ACT_VAR_INFO, c, l, 0)?;
    if info[0] == 0 {
        return Ok(None);
    }
    Ok(Some(BridgeEq {
        qual: c,
        anchor_var: ovar_ptr,
        anchor_rti: ovar.varno,
        anchor_att: ovar.attno,
        opno,
        coll: info[1] as u32,
    }))
}

fn remove_from_jointree<H: PlanHost>(
    host: &H,
    jt: u64,
    e_rti: u32,
    join_eq: u64,
    lifted: &mut Vec<u64>,
    removed: &mut bool,
    collapsed_jrti: &mut u32,
) -> Result<u64, H::Error> {
    if jt == 0 {
        return Ok(0);
    }
    match host.node_tag(jt)? {
        NT_REF => {
            if host.ref_rtindex(jt)? == e_rti {
                *removed = true;
                return Ok(0);
            }
            Ok(jt)
        }
        NT_FROM => {
            let (fl, quals) = host.jointree_from_fields(jt)?;
            let n = host.len_of(fl)?;
            let mut newlist = Vec::with_capacity(n);
            let mut newquals = Vec::new();
            for i in 0..n {
                let child = host.nth_ptr(fl, i)?;
                let kept = remove_from_jointree(
                    host,
                    child,
                    e_rti,
                    join_eq,
                    &mut newquals,
                    removed,
                    collapsed_jrti,
                )?;
                if kept != 0 {
                    newlist.push(kept);
                }
            }
            if quals != 0 {
                let im = host.ands_implicit(quals)?;
                let m = host.len_of(im)?;
                for i in 0..m {
                    let c = host.nth_ptr(im, i)?;
                    if c != join_eq {
                        newquals.push(c);
                    }
                }
            }
            newquals.extend_from_slice(lifted);
            let mut payload = Vec::with_capacity(newlist.len() + newquals.len());
            payload.extend_from_slice(&newlist);
            payload.extend_from_slice(&newquals);
            let _ = host.ext(
                PK_SET_FROM,
                jt,
                newlist.len() as u64,
                newquals.len() as i32,
                &payload,
                &[],
                &mut [],
            )?;
            Ok(jt)
        }
        NT_JOIN => {
            let jh = host.join_head(jt)?;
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
                    let mut rem = Vec::new();
                    if jh.quals != 0 {
                        let im = host.ands_implicit(jh.quals)?;
                        let m = host.len_of(im)?;
                        for i in 0..m {
                            let c = host.nth_ptr(im, i)?;
                            if c != join_eq {
                                rem.push(c);
                            }
                        }
                    }
                    rem.extend_from_slice(&child_lifted);
                    if nl == 0 || nr == 0 {
                        let jrti = host.join_index(jt)?;
                        if jrti != 0 {
                            *collapsed_jrti = jrti;
                        }
                        lifted.extend_from_slice(&rem);
                        return Ok(if nl != 0 { nl } else { nr });
                    }
                    let _ = host.ext(PK_SET_JOIN, jt, nl, 0, &[nr], &[], &mut [])?;
                    let _ = host.ext(PK_SET_JOIN, jt, 0, 1, &rem, &[], &mut [])?;
                }
                Ok(jt)
            } else if jh.kind == 1 {
                let nl = remove_from_jointree(
                    host,
                    jh.larg,
                    e_rti,
                    join_eq,
                    lifted,
                    removed,
                    collapsed_jrti,
                )?;
                let _ = host.ext(PK_SET_JOIN, jt, nl, 2, &[], &[], &mut [])?;
                Ok(jt)
            } else {
                Ok(jt)
            }
        }
        _ => Ok(jt),
    }
}

fn fetch_rel_oid<H: PlanHost>(
    host: &H,
    rtable: u64,
    rti: u32,
    is_anchor: bool,
) -> Result<Option<u32>, H::Error> {
    let Some((rte, head)) = host.fetch_rte(rtable, rti)? else {
        return Ok(None);
    };
    if head.kind != RTE_K_RELATION || (head.flags & (RTE_F_HAS_SEC | RTE_F_LATERAL)) != 0 {
        return Ok(None);
    }
    let info = host.ext0(PK_RTE_ENTITY, rte, 0, i32::from(is_anchor))?;
    Ok((info[0] != 0).then_some(info[1] as u32))
}

fn strip_one_in_query<H: PlanHost>(host: &H, q: u64) -> Result<bool, H::Error> {
    let qh = host.query_head(q)?;
    let mut top = InnerCluster {
        rtis: BTreeSet::new(),
        quals: Vec::new(),
    };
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
            let sc = host.ext0(PK_SINGLE_COL, q, u64::from(r), 0)?;
            if sc[0] == 0 {
                continue;
            }
            let e_att = sc[1] as i16;
            let mut eqs = Vec::new();
            for &c in &cl.quals {
                if let Some(eq) = match_bridge_eq(host, c, r, e_att, &cl.rtis)? {
                    eqs.push(eq);
                }
            }
            if eqs.is_empty() {
                continue;
            }
            let pk = host.ext0(PK_CHECK_PK, u64::from(e_relid), e_att as u64, 0)?;
            if pk[0] == 0 {
                continue;
            }
            let (pk_opfamily, pk_coll) = (pk[1] as u32, pk[2] as u32);
            for eq in &eqs {
                let Some(a_relid) = fetch_rel_oid(host, qh.rtable, eq.anchor_rti, true)? else {
                    continue;
                };
                let fk = host.ext(
                    PK_CHECK_FK,
                    u64::from(a_relid),
                    u64::from(e_relid),
                    0,
                    &[
                        eq.anchor_att as u64,
                        e_att as u64,
                        u64::from(eq.opno),
                        u64::from(eq.coll),
                        u64::from(pk_opfamily),
                        u64::from(pk_coll),
                    ],
                    &[],
                    &mut [],
                )?;
                if fk[0] == 0 {
                    continue;
                }
                let need_notnull = eqs.len() == 1 && fk[1] == 0;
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
                let _ = host.ext(
                    PK_REPLACE_AND_FINISH,
                    q,
                    new_jt,
                    i32::from(need_notnull),
                    &[
                        u64::from(r),
                        e_att as u64,
                        u64::from(collapsed_jrti),
                        eq.anchor_var,
                    ],
                    &[],
                    &mut [],
                )?;
                return Ok(true);
            }
        }
    }
    Ok(false)
}

fn contains_dml<H: PlanHost>(host: &H, q: u64) -> Result<bool, H::Error> {
    if q == 0 {
        return Ok(false);
    }
    let qh = host.query_head(q)?;
    if (qh.flags & QF_SELECT) == 0 || (qh.flags & QF_HAS_ROWMARKS) != 0 {
        return Ok(true);
    }
    let ch = host.br0(BR_WALK_COLLECT, q, 0, 0)?[0];
    let n = host.len_of(ch)?;
    let mut bad = false;
    for i in 0..n {
        if contains_dml(host, host.nth_ptr(ch, i)?)? {
            bad = true;
            break;
        }
    }
    host.drop_list(ch)?;
    Ok(bad)
}

fn pg_inlines<H: PlanHost>(
    host: &H,
    cte: u64,
    qstack: &[u64],
    base: usize,
) -> Result<bool, H::Error> {
    let m = host.ext0(PK_CTE_INLINES_META, cte, 0, 0)?;
    if m[0] == 0 {
        return Ok(false);
    }
    let body = m[1];
    let refcount = m[2];
    if (host.query_head(body)?.flags & QF_SELECT) == 0
        || contains_dml(host, body)?
        || (refcount > 1 && outer_selfref(host, body, qstack, base, 0)?)
        || host.is_volatile(body)?
    {
        return Ok(false);
    }
    Ok(true)
}

fn outer_selfref<H: PlanHost>(
    host: &H,
    root_node: u64,
    qstack: &[u64],
    base: usize,
    start_depth: u32,
) -> Result<bool, H::Error> {
    let items = host.ext0(PK_COLLECT_CTE_RTES, root_node, u64::from(start_depth), 0)?[0];
    let n = host.len_of(items)?;
    let mut found = false;
    let mut i = 0;
    while i + 1 < n {
        let rte_ptr = host.nth_ptr(items, i)?;
        let depth = host.nth_ptr(items, i + 1)? as u32;
        i += 2;
        let rte = host.rte_head(rte_ptr)?;
        if rte.kind != RTE_K_CTE || rte.ctelevelsup < depth {
            continue;
        }
        if (rte.flags & RTE_F_SELF_REF) != 0 {
            found = true;
            break;
        }
        let owner_idx = base + (rte.ctelevelsup - depth) as usize;
        let Some(&owner_q) = qstack.get(owner_idx) else {
            continue;
        };
        let ctes = host.query_tail(owner_q)?.ctes;
        let nc = host.len_of(ctes)?;
        let mut read_cte = 0u64;
        for j in 0..nc {
            let c = host.nth_ptr(ctes, j)?;
            if host.cte_matches(c, rte_ptr)? {
                read_cte = c;
            }
        }
        if read_cte != 0 {
            let m = host.ext0(PK_CTE_INLINES_META, read_cte, 0, 0)?;
            if m[2] <= 1
                && pg_inlines(host, read_cte, qstack, owner_idx)?
                && outer_selfref(host, m[1], qstack, owner_idx, 0)?
            {
                found = true;
                break;
            }
        }
    }
    host.drop_list(items)?;
    Ok(found)
}

fn null_unread_outputs<H: PlanHost>(host: &H, qstack: &[u64], cte: u64) -> Result<(), H::Error> {
    if !pg_inlines(host, cte, qstack, 0)? {
        return Ok(());
    }
    let body = host.ext0(PK_CTE_INLINES_META, cte, 0, 0)?[1];
    let bh = host.query_head(body)?;
    if (bh.flags & QF_HAS_SETOPS) != 0 {
        return Ok(());
    }
    let owner = qstack[0];
    let rd = host.ext0(PK_CTE_READS, owner, cte, 0)?;
    if rd[0] != 0 {
        return Ok(());
    }
    let read_bms = rd[1];
    let ntl = host.len_of(bh.tlist)?;
    for i in 0..ntl {
        let tle_ptr = host.nth_ptr(bh.tlist, i)?;
        let tle = host.tle_head(tle_ptr)?;
        if !tle.resjunk
            && tle.sortgroupref == 0
            && !host.bms_member(read_bms, i32::from(tle.resno))?
            && host.node_tag(tle.expr)? != NT_CONST
            && !host.is_volatile(tle.expr)?
            && host.ext0(PK_NULL_TLE, tle_ptr, 0, 0)?[0] != 0
            && !outer_selfref(host, tle.expr, qstack, 0, 1)?
        {
            let _ = host.ext0(PK_NULL_TLE, tle_ptr, 0, 1)?;
        }
    }
    host.drop_bms(read_bms)?;
    Ok(())
}

fn strip_query<H: PlanHost>(host: &H, q: u64, qstack: &mut Vec<u64>) -> Result<bool, H::Error> {
    if q == 0 {
        return Ok(false);
    }
    let qh = host.query_head(q)?;
    if (qh.flags & QF_SELECT) == 0 || (qh.flags & QF_HAS_ROWMARKS) != 0 {
        return Ok(false);
    }
    qstack.insert(0, q);
    let mut found = false;
    if (qh.flags & QF_HAS_SETOPS) == 0 && qh.jointree != 0 {
        while strip_one_in_query(host, q)? {
            found = true;
        }
    }
    let qt = host.query_tail(q)?;
    let nc = host.len_of(qt.ctes)?;
    for i in 0..nc {
        let cte = host.nth_ptr(qt.ctes, i)?;
        null_unread_outputs(host, qstack, cte)?;
        let cq = host.cte_query(cte)?;
        found |= strip_query(host, cq, qstack)?;
    }
    let nr = host.len_of(qh.rtable)?;
    for i in 0..nr {
        let rte = host.rte_head(host.nth_ptr(qh.rtable, i)?)?;
        if rte.kind == RTE_K_SUBQUERY && (rte.flags & RTE_F_SEC_BARRIER) == 0 {
            found |= strip_query(host, rte.payload, qstack)?;
        }
    }
    if (qh.flags & QF_HAS_SUBLINKS) != 0 {
        let sqs = host.br0(BR_WALK_COLLECT, q, 0, 1)?[0];
        let ns = host.len_of(sqs)?;
        for i in 0..ns {
            found |= strip_query(host, host.nth_ptr(sqs, i)?, qstack)?;
        }
        host.drop_list(sqs)?;
    }
    qstack.remove(0);
    Ok(found)
}

/// Top-level safe-Rust entry point for `sift_agg_pk_strip`.
pub(crate) fn run_pk_strip<H: PlanHost>(host: &H, q: u64) -> Result<bool, H::Error> {
    if q == 0 || (host.query_head(q)?.flags & QF_SELECT) == 0 {
        return Ok(false);
    }
    let mut qstack = Vec::new();
    strip_query(host, q, &mut qstack)
}
