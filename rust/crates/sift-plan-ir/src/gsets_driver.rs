//! Host-trait driver for `GROUPING SETS` simplification and pruning (`src/agg/plan/gsets.c`).

use crate::gsets_prune::{
    GSET_PRUNE_MAX_SETS, GsetBoolOp, GsetCteIr, GsetExprIr, GsetJoinKind, GsetJoinNode, GsetPruneGraph, GsetQueryIr,
    GsetRteIr, GsetRteKind, GsetSetOpNode, GsetTargetIr, is_single_set_plain_group_by,
};
use crate::pg_ast::{
    PG_JOIN_INNER, PG_JOIN_LEFT, PG_JOIN_RIGHT, PG_NODE_FROM_EXPR, PG_NODE_JOIN_EXPR, PG_NODE_QUERY,
    PG_NODE_RANGE_TBL_REF, PG_NODE_SETOP, PG_Q_HAS_DISTINCT, PG_Q_HAS_DISTINCT_ON, PG_Q_HAS_GSETS, PG_Q_HAS_LIMIT,
    PG_Q_HAS_MOD_CTE, PG_Q_HAS_OFFSET, PG_Q_HAS_ROWMARKS, PG_Q_HAS_SETOPS, PG_Q_HAS_SRFS, PG_Q_HAS_SUBLINKS,
    PG_Q_HAS_WINDOW, PG_Q_SELECT, PG_RTE_CTE, PG_RTE_SEC_QUALS, PG_RTE_SELF_REF, PG_RTE_SUBQUERY, QueryTree,
};

/// Decoded single step of an expression node provided by [`GsetHost`].
#[derive(Clone, Debug)]
pub enum GsetHostExpr<N, L> {
    Var { rti: u32, attno: i16 },
    Relabel(Option<N>),
    StrictCall(L),
    NullTest { is_not_null: bool, arg: Option<N> },
    BoolOp { op: GsetBoolOp, args_list: L },
    BoolTestTrueFalse(Option<N>),
    SaopAnyStrict(Option<N>),
    SubLinkAny(Option<N>),
    Opaque,
}

/// Host abstraction over PostgreSQL AST nodes for `gsets.c` passes.
pub trait GsetHost: QueryTree {
    fn expanded_sets(&self, sets: Self::List) -> Vec<Vec<u32>>;

    fn query_props(
        &mut self,
        q: Self::Node,
        want_quals_pass: bool,
        want_prune: bool,
    ) -> Result<(bool, bool, bool), Self::Error>;
    fn expr_step(&mut self, n: Self::Node) -> Result<GsetHostExpr<Self::Node, Self::List>, Self::Error>;
    fn target_info(
        &mut self,
        q: Self::Node,
        te: Self::Node,
        want_plain: bool,
        want_group: bool,
    ) -> Result<GsetTargetIr, Self::Error>;
    fn window_plain_var(&mut self, q: Self::Node, sgc: Self::Node) -> Result<(u32, i16), Self::Error>;
    fn asks_grouping(&mut self, q: Self::Node) -> Result<bool, Self::Error>;
    fn expand_sets(&mut self, q: Self::Node, max_sets: i32) -> Result<Self::List, Self::Error>;
    fn clear_plain_gsets(&mut self, q: Self::Node) -> Result<(), Self::Error>;
    fn apply_kept_sets(
        &mut self,
        q: Self::Node,
        sets_list: Self::List,
        kept_indices: &[u32],
    ) -> Result<(), Self::Error>;
}

fn collect_group_refs<H: GsetHost>(host: &H, gclause: H::List) -> Vec<u32> {
    host.cells(gclause).flatten().map(|item| host.sgc_ref(item)).collect()
}

/// Runs `sift_agg_plain_grouping_sets` across every query in `root_q`.
pub fn run_plain_grouping_sets<H: GsetHost>(host: &mut H, root_q: Option<H::Node>) -> Result<(), H::Error> {
    let Some(root_q) = root_q else {
        return Ok(());
    };
    host.check_stack_and_int()?;
    let qi = host.query_info(root_q);
    if (qi.flags & PG_Q_HAS_GSETS) != 0 {
        let sets = host.expand_sets(root_q, 2)?;
        let expanded = host.expanded_sets(sets);
        let n_sets = expanded.len();
        if n_sets == 1 {
            let first = &expanded[0];
            let grefs = collect_group_refs(host, qi.gclause);
            if is_single_set_plain_group_by(n_sets, first, &grefs) && !host.asks_grouping(root_q)? {
                host.clear_plain_gsets(root_q)?;
            }
        }
    }
    for child in host.children(root_q)? {
        run_plain_grouping_sets(host, Some(child))?;
    }
    Ok(())
}

fn tree_has_grouping_sets<H: GsetHost>(host: &mut H, q: H::Node) -> Result<bool, H::Error> {
    host.check_stack_and_int()?;
    let qi = host.query_info(q);
    if (qi.flags & PG_Q_HAS_GSETS) != 0 {
        return Ok(true);
    }
    for child in host.children(q)? {
        if tree_has_grouping_sets(host, child)? {
            return Ok(true);
        }
    }
    Ok(false)
}

fn extract_expr_list<H: GsetHost>(
    host: &mut H,
    graph: &mut GsetPruneGraph,
    list: H::List,
) -> Result<Vec<u32>, H::Error> {
    host.cells(list).map(|item| extract_expr(host, graph, item)).collect()
}

fn extract_expr<H: GsetHost>(host: &mut H, graph: &mut GsetPruneGraph, node: Option<H::Node>) -> Result<u32, H::Error> {
    let Some(node) = node else {
        return Ok(graph.push_expr(GsetExprIr::Opaque));
    };
    host.check_stack_and_int()?;
    match host.expr_step(node)? {
        GsetHostExpr::Var { rti, attno } => Ok(graph.push_expr(GsetExprIr::Var { rti, attno })),
        GsetHostExpr::Relabel(arg) => extract_expr(host, graph, arg),
        GsetHostExpr::StrictCall(list) => {
            let ids = extract_expr_list(host, graph, list)?;
            Ok(graph.push_expr(GsetExprIr::StrictCall(ids)))
        }
        GsetHostExpr::NullTest { is_not_null, arg } => {
            let aid = extract_expr(host, graph, arg)?;
            Ok(graph.push_expr(GsetExprIr::NullTest { is_not_null, arg: aid }))
        }
        GsetHostExpr::BoolOp { op, args_list } => {
            let ids = extract_expr_list(host, graph, args_list)?;
            Ok(graph.push_expr(GsetExprIr::BoolOp { op, args: ids }))
        }
        GsetHostExpr::BoolTestTrueFalse(arg) | GsetHostExpr::SaopAnyStrict(arg) | GsetHostExpr::SubLinkAny(arg) => {
            let aid = extract_expr(host, graph, arg)?;
            let ir = match host.expr_step(node)? {
                GsetHostExpr::BoolTestTrueFalse(_) => GsetExprIr::BoolTestTrueFalse { arg: aid },
                GsetHostExpr::SaopAnyStrict(_) => GsetExprIr::SaopAnyStrict { lhs: aid },
                _ => GsetExprIr::SubLinkAny { testexpr: aid },
            };
            Ok(graph.push_expr(ir))
        }
        GsetHostExpr::Opaque => Ok(graph.push_expr(GsetExprIr::Opaque)),
    }
}

fn extract_join<H: GsetHost>(
    host: &mut H,
    graph: &mut GsetPruneGraph,
    node: Option<H::Node>,
) -> Result<Option<u32>, H::Error> {
    let Some(node) = node else {
        return Ok(None);
    };
    host.check_stack_and_int()?;
    let ji = host.join_info(node);
    match ji.kind {
        PG_NODE_RANGE_TBL_REF => Ok(Some(graph.push_join_node(GsetJoinNode::RangeTblRef { rti: ji.rti as u32 }))),
        PG_NODE_FROM_EXPR => {
            let items = host.cells(host.from_items(node));
            let mut kids = Vec::with_capacity(items.len());
            for item in items {
                if let Some(cid) = extract_join(host, graph, item)? {
                    kids.push(cid);
                }
            }
            let qual = if ji.quals.is_none() { None } else { Some(extract_expr(host, graph, ji.quals)?) };
            Ok(Some(graph.push_join_node(GsetJoinNode::From { children: kids, qual })))
        }
        PG_NODE_JOIN_EXPR => {
            let larg = extract_join(host, graph, ji.a)?.unwrap_or(u32::MAX);
            let rarg = extract_join(host, graph, ji.b)?.unwrap_or(u32::MAX);
            let qual = if ji.quals.is_none() { None } else { Some(extract_expr(host, graph, ji.quals)?) };
            let kind = match ji.jtype {
                PG_JOIN_INNER => GsetJoinKind::Inner,
                PG_JOIN_LEFT => GsetJoinKind::Left,
                PG_JOIN_RIGHT => GsetJoinKind::Right,
                _ => GsetJoinKind::Other,
            };
            Ok(Some(graph.push_join_node(GsetJoinNode::Join { kind, larg, rarg, qual })))
        }
        _ => Ok(None),
    }
}

fn extract_setop<H: GsetHost>(
    host: &mut H,
    graph: &mut GsetPruneGraph,
    node: Option<H::Node>,
) -> Result<Option<u32>, H::Error> {
    let Some(node) = node else {
        return Ok(None);
    };
    host.check_stack_and_int()?;
    let ji = host.join_info(node);
    let ir = if ji.kind == PG_NODE_RANGE_TBL_REF {
        GsetSetOpNode::RangeTblRef { rti: ji.rti as u32 }
    } else if ji.kind == PG_NODE_SETOP {
        GsetSetOpNode::SetOp {
            is_union_all: ji.jtype != 0,
            larg: extract_setop(host, graph, ji.a)?.unwrap_or(u32::MAX),
            rarg: extract_setop(host, graph, ji.b)?.unwrap_or(u32::MAX),
        }
    } else {
        return Ok(None);
    };
    Ok(Some(graph.push_setop_node(ir)))
}

fn extract_query<H: GsetHost>(
    host: &mut H,
    graph: &mut GsetPruneGraph,
    q_ptrs: &mut Vec<(H::Node, H::List)>,
    q: H::Node,
) -> Result<u32, H::Error> {
    host.check_stack_and_int()?;
    let qi = host.query_info(q);
    let is_select = (qi.flags & PG_Q_SELECT) != 0;
    let has_setops = (qi.flags & PG_Q_HAS_SETOPS) != 0;
    let has_window = (qi.flags & PG_Q_HAS_WINDOW) != 0;
    let union_all_ok = is_select
        && has_setops
        && (qi.flags
            & (PG_Q_HAS_LIMIT
                | PG_Q_HAS_OFFSET
                | PG_Q_HAS_ROWMARKS
                | PG_Q_HAS_MOD_CTE
                | PG_Q_HAS_SRFS
                | PG_Q_HAS_DISTINCT
                | PG_Q_HAS_DISTINCT_ON))
            == 0;
    let (quals_safe, passthrough_safe, prune_eligible) =
        host.query_props(q, is_select && !has_setops, (qi.flags & PG_Q_HAS_GSETS) != 0)?;

    let entries = host.cells(qi.rtable);
    let mut ir = GsetQueryIr {
        is_select,
        has_setops,
        has_window_funcs: has_window,
        union_all_passthrough_ok: union_all_ok,
        quals_safe,
        passthrough_safe,
        prune_eligible,
        n_rtes: entries.len() as u32,
        ..GsetQueryIr::default()
    };

    if quals_safe && qi.jointree.is_some() {
        ir.jointree_root = extract_join(host, graph, qi.jointree)?;
    }
    if union_all_ok {
        ir.setop_root = extract_setop(host, graph, qi.setops)?;
    }
    if passthrough_safe || prune_eligible {
        let targets = host.cells(qi.tlist);
        ir.targets.reserve(targets.len());
        for te in targets.flatten() {
            ir.targets.push(host.target_info(q, te, passthrough_safe, prune_eligible)?);
        }
    }
    if passthrough_safe && has_window {
        for item in host.cells(qi.wclause).flatten() {
            let part = host.wc_partition(item);
            let mut pairs = Vec::new();
            for item in host.cells(part).flatten() {
                let (rti, att) = host.window_plain_var(q, item)?;
                if rti > 0 && att > 0 {
                    pairs.push((rti, att));
                }
            }
            ir.window_partitions.push(pairs);
        }
    }
    let mut expanded_ptr = H::NIL;
    if prune_eligible {
        let sets = host.expand_sets(q, GSET_PRUNE_MAX_SETS as i32)?;
        let expanded = host.expanded_sets(sets);
        let ns = expanded.len();
        if ns > 0 && ns < GSET_PRUNE_MAX_SETS {
            expanded_ptr = sets;
            ir.expanded_sets = expanded;
            ir.group_clause_refs = collect_group_refs(host, qi.gclause);
        }
    }

    let qid = graph.push_query(ir);
    q_ptrs.push((q, expanded_ptr));

    let mut rtes = Vec::new();
    for (i, rte_ptr) in entries.enumerate() {
        let Some(rte_ptr) = rte_ptr else { continue };
        let rti = (i + 1) as u32;
        let rte = host.rte_info(rte_ptr);
        let has_sec = (rte.flags & PG_RTE_SEC_QUALS) != 0;
        if let (PG_RTE_SUBQUERY, Some(sub)) = (rte.kind, rte.subquery) {
            let sub_qid = extract_query(host, graph, q_ptrs, sub)?;
            rtes.push(GsetRteIr {
                rti,
                has_security_quals: has_sec,
                kind: GsetRteKind::Subquery { query_id: sub_qid },
            });
        } else if rte.kind == PG_RTE_CTE {
            rtes.push(GsetRteIr {
                rti,
                has_security_quals: has_sec,
                kind: GsetRteKind::Cte {
                    name: rte.ctename.into(),
                    levelsup: rte.ctelevelsup,
                    self_reference: (rte.flags & PG_RTE_SELF_REF) != 0,
                },
            });
        } else if has_sec {
            rtes.push(GsetRteIr { rti, has_security_quals: true, kind: GsetRteKind::Other });
        }
    }

    let mut sublink_qids = Vec::new();
    if (qi.flags & PG_Q_HAS_SUBLINKS) != 0 {
        for sub_q in host.collect_sublink_queries(q)? {
            sublink_qids.push(extract_query(host, graph, q_ptrs, sub_q)?);
        }
    }

    let mut ctes = Vec::new();
    for item in host.cells(qi.ctes).flatten() {
        let cte = host.cte_info(item);
        let body_query_id = if let Some(body) = cte.ctequery.filter(|&n| host.node_kind(n) == PG_NODE_QUERY) {
            Some(extract_query(host, graph, q_ptrs, body)?)
        } else {
            None
        };
        ctes.push(GsetCteIr { name: cte.name.into(), recursive: cte.recursive, refcount: cte.refcount, body_query_id });
    }

    let slot = &mut graph.queries[qid as usize];
    slot.rtes = rtes;
    slot.sublink_queries = sublink_qids;
    slot.ctes = ctes;
    Ok(qid)
}

/// Runs `sift_agg_prune_grouping_sets` over `root_q`.
pub fn run_prune_grouping_sets<H: GsetHost>(host: &mut H, root_q: Option<H::Node>) -> Result<bool, H::Error> {
    let Some(root_q) = root_q else {
        return Ok(false);
    };
    let qi = host.query_info(root_q);
    if (qi.flags & PG_Q_SELECT) == 0 || (qi.flags & PG_Q_HAS_MOD_CTE) != 0 {
        return Ok(false);
    }
    if !tree_has_grouping_sets(host, root_q)? {
        return Ok(false);
    }
    let mut graph = GsetPruneGraph::default();
    let mut q_ptrs = Vec::new();
    let root_qid = extract_query(host, &mut graph, &mut q_ptrs, root_q)?;
    let actions = graph.solve(root_qid);
    for act in &actions {
        let (tq, sets_list) = q_ptrs[act.query_id as usize];
        host.apply_kept_sets(tq, sets_list, &act.kept_set_indices)?;
    }
    Ok(!actions.is_empty())
}
