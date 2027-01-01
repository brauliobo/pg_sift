//! Safe Rust driver for window-subquery reader property analysis (`src/agg/plan/cte_read_window.c`).

use std::collections::BTreeSet;

use crate::pg_ast::{
    EC_ALLOW_IS_NULL, EC_ALLOW_NON_HASH_OP, PG_JOIN_FULL, PG_NODE_CONST, PG_NODE_JOIN_EXPR, PG_NODE_QUERY,
    PG_NODE_RANGE_TBL_REF, PG_Q_HAS_AGGS, PG_Q_HAS_DISTINCT, PG_Q_HAS_GROUP_CLAUSE, PG_Q_HAS_GSETS, PG_Q_HAS_LIMIT,
    PG_Q_HAS_OFFSET, PG_Q_HAS_ROWMARKS, PG_Q_HAS_SETOPS, PG_Q_HAS_SRFS, PG_Q_HAS_SUBLINKS, PG_Q_HAS_WINDOW,
    PG_Q_SELECT, PG_RTE_CTE, PG_RTE_LATERAL, PG_RTE_SEC_QUALS, PG_RTE_SELF_REF, PG_RTE_SUBQUERY, PgVarInfo, QueryTree,
    RT_LOCAL_UNCOND_W, RT_UNCOND, RT_UNCOND_W, RT_WHOLE,
};

/// Result of looking up a `TargetEntry` by `resno`.
#[derive(Copy, Clone, Debug)]
pub struct WinTleInfo<N> {
    pub resjunk: bool,
    pub ressortgroupref: u32,
    pub expr: N,
}

/// Host callbacks required by `cte_window_driver`.
pub trait CteWindowHost: QueryTree {
    fn has_outer_ref(&mut self, n: Self::Node) -> Result<bool, Self::Error>;
    fn planner_replaces(&mut self, n: Self::Node) -> Result<bool, Self::Error>;
    fn replaces_targets(&mut self, list: Self::List) -> Result<bool, Self::Error>;
    fn tle_by_resno(&self, tlist: Self::List, resno: i16) -> Option<WinTleInfo<Self::Node>>;
    fn sgc_expr(&mut self, sgc: Self::Node, tlist: Self::List) -> Result<Option<Self::Node>, Self::Error>;
    fn equal(&mut self, a: Self::Node, b: Self::Node) -> Result<bool, Self::Error>;
    fn pull_vars(&mut self, n: Self::Node) -> Result<Vec<PgVarInfo>, Self::Error>;
    fn quals_ec_safe(&mut self, quals: Option<Self::Node>, flags: u8) -> Result<bool, Self::Error>;
    fn and_clauses(&mut self, quals: Option<Self::Node>) -> Result<Self::List, Self::Error>;
    fn contain_window_func(&mut self, n: Self::Node) -> Result<bool, Self::Error>;
    fn cte_inlined(&mut self, cte: Self::Node) -> Result<bool, Self::Error>;
    fn folded_query_cached(
        &mut self,
        cache: Option<Self::Node>,
        q: Self::Node,
    ) -> Result<Option<Self::Node>, Self::Error>;
}

/// Output of `run_window_subquery_props`.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct WindowPropsResult {
    pub matched: bool,
    pub post_join_filter: bool,
    pub rti: u32,
    pub rt_flag: u8,
}

struct WindowQualsState<N> {
    window: N,
    wrappers: Vec<(N, u32, Option<N>)>,
    seen_cols: BTreeSet<i16>,
    seen_exprs: Vec<N>,
    simple: bool,
    pushable: bool,
    partition_col: bool,
}

fn window_quals_safe<H: CteWindowHost>(h: &mut H, quals: H::Node) -> Result<bool, H::Error> {
    Ok(!h.has_outer_ref(quals)? && !h.planner_replaces(quals)? && !h.contain_volatile(quals)?)
}

fn attno_in_all_window_partitions<H: CteWindowHost>(h: &mut H, attno: i16, sub: H::Node) -> Result<bool, H::Error> {
    if attno <= 0 {
        return Ok(false);
    }
    let qi = h.query_info(sub);
    let Some(te) = h.tle_by_resno(qi.tlist, attno) else { return Ok(false) };
    if te.resjunk {
        return Ok(false);
    }
    for wc in h.cells(qi.wclause).flatten() {
        let mut in_part = false;
        for sgc in h.cells(h.wc_partition(wc)).flatten() {
            let sref = h.sgc_ref(sgc);
            let same = (te.ressortgroupref != 0 && sref == te.ressortgroupref) || {
                let se = h.sgc_expr(sgc, qi.tlist)?;
                if let Some(se) = se { h.equal(te.expr, se)? } else { false }
            };
            if same {
                in_part = true;
                break;
            }
        }
        if !in_part {
            return Ok(false);
        }
    }
    Ok(true)
}

fn map_var_to_win_cols<H: CteWindowHost>(
    h: &mut H,
    attno: i16,
    wraps: &[(H::Node, u32, Option<H::Node>)],
    from_wrap: usize,
) -> Result<Option<BTreeSet<i16>>, H::Error> {
    if attno <= 0 {
        return Ok(None);
    }
    let mut cur = BTreeSet::new();
    cur.insert(attno);
    for &(wrap, rti, _) in &wraps[from_wrap..] {
        let mut next = BTreeSet::new();
        let tlist = h.query_info(wrap).tlist;
        for &att in &cur {
            let Some(te) = h.tle_by_resno(tlist, att) else { return Ok(None) };
            if te.resjunk || h.contain_volatile(te.expr)? || h.planner_replaces(te.expr)? || h.has_outer_ref(te.expr)? {
                return Ok(None);
            }
            let vars = h.pull_vars(te.expr)?;
            if vars.is_empty() {
                return Ok(None);
            }
            for wv in vars {
                if wv.levelsup != 0 || wv.varno != rti || wv.varattno <= 0 {
                    return Ok(None);
                }
                next.insert(wv.varattno);
            }
        }
        cur = next;
    }
    Ok(Some(cur))
}

fn window_quals_status<H: CteWindowHost>(
    h: &mut H,
    quals: Option<H::Node>,
    rti: u32,
    start: usize,
    check: &mut WindowQualsState<H::Node>,
) -> Result<bool, H::Error> {
    check.simple &= h.quals_ec_safe(quals, EC_ALLOW_IS_NULL | EC_ALLOW_NON_HASH_OP)?;
    let clauses = h.and_clauses(quals)?;
    let win_tlist = h.query_info(check.window).tlist;
    for c in h.cells(clauses).flatten() {
        if h.node_kind(c) == PG_NODE_CONST {
            continue;
        }
        let vars = h.pull_vars(c)?;
        if vars.is_empty() {
            return Ok(false);
        }
        check.simple &= vars.len() == 1;
        let mut pushable = true;
        for v in vars {
            if v.levelsup != 0 || v.varno != rti {
                return Ok(false);
            }
            let Some(cols) = map_var_to_win_cols(h, v.varattno, &check.wrappers, start)? else {
                return Ok(false);
            };
            for col in cols {
                let Some(te) = h.tle_by_resno(win_tlist, col) else { return Ok(false) };
                if te.resjunk {
                    return Ok(false);
                }
                let pcol = attno_in_all_window_partitions(h, col, check.window)?;
                pushable &= pcol;
                check.partition_col |= pcol;
                check.simple &= !h.contain_window_func(te.expr)?;
                if check.simple {
                    let mut dup_expr = false;
                    for &prev in &check.seen_exprs {
                        if h.equal(prev, te.expr)? {
                            dup_expr = true;
                            break;
                        }
                    }
                    check.simple = !check.seen_cols.contains(&col) && !dup_expr;
                    check.seen_cols.insert(col);
                    check.seen_exprs.push(te.expr);
                }
            }
        }
        check.pushable |= pushable;
    }
    Ok(true)
}

fn window_input<H: CteWindowHost>(
    h: &mut H,
    q: H::Node,
    rti: u32,
    stack: &mut Vec<H::Node>,
) -> Result<Option<H::Node>, H::Error> {
    let Some(rte) = h.rte_at(q, rti) else {
        return Ok(None);
    };
    let info = h.rte_info(rte);
    if (info.flags & (PG_RTE_SEC_QUALS | PG_RTE_LATERAL)) != 0 {
        return Ok(None);
    }
    let mut sub = None;
    if info.kind == PG_RTE_SUBQUERY {
        sub = info.subquery;
    } else if info.kind == PG_RTE_CTE
        && (info.flags & PG_RTE_SELF_REF) == 0
        && (info.ctelevelsup as usize) < stack.len()
    {
        let owner = stack[info.ctelevelsup as usize];
        if let Some((cte, ci)) = h.find_cte(owner, &info.ctename)
            && h.cte_inlined(cte)?
            && let Some(body) = ci.ctequery.filter(|&n| h.node_kind(n) == PG_NODE_QUERY)
        {
            sub = Some(body);
            stack.drain(0..info.ctelevelsup as usize);
        }
    }
    if let Some(sub) = sub {
        stack.insert(0, sub);
    }
    Ok(sub)
}

fn window_over_full_join<H: CteWindowHost>(
    h: &mut H,
    q: H::Node,
    stack: &mut Vec<H::Node>,
    folded_cache: Option<H::Node>,
) -> Result<bool, H::Error> {
    h.check_stack_and_int()?;

    let qi = h.query_info(q);
    const DISALLOWED: u32 = PG_Q_HAS_ROWMARKS
        | PG_Q_HAS_SETOPS
        | PG_Q_HAS_LIMIT
        | PG_Q_HAS_OFFSET
        | PG_Q_HAS_AGGS
        | PG_Q_HAS_GROUP_CLAUSE
        | PG_Q_HAS_GSETS
        | PG_Q_HAS_DISTINCT
        | PG_Q_HAS_SRFS
        | PG_Q_HAS_SUBLINKS;
    if (qi.flags & PG_Q_SELECT) == 0 || (qi.flags & DISALLOWED) != 0 || h.contain_volatile(q)? {
        return Ok(false);
    }
    let Some(fq) = h.folded_query_cached(folded_cache, q)? else { return Ok(false) };
    let fqi = h.query_info(fq);
    if fqi.having.is_some() {
        return Ok(false);
    }
    let Some(root) = fqi.jointree else { return Ok(false) };
    let fj = h.join_info(root);
    let Some(from) = h.single_from(root) else { return Ok(false) };
    if fj.quals.is_some() {
        if (qi.flags & PG_Q_HAS_WINDOW) != 0 {
            return Ok(false);
        }
        return Ok(run_window_subquery_props(h, q, fq, stack, false, 0, folded_cache, true)?.matched);
    }

    let from_j = h.join_info(from);
    if from_j.kind == PG_NODE_JOIN_EXPR {
        return Ok(from_j.jtype == PG_JOIN_FULL);
    }
    if from_j.kind == PG_NODE_RANGE_TBL_REF && from_j.rti > 0 {
        let Some(sub) = window_input(h, q, from_j.rti as u32, stack)? else { return Ok(false) };
        return window_over_full_join(h, sub, stack, folded_cache);
    }
    Ok(false)
}

pub fn run_window_subquery_props<H: CteWindowHost>(
    h: &mut H,
    q: H::Node,
    f: H::Node,
    stack: &[H::Node],
    whole: bool,
    nrtable: u32,
    folded_cache: Option<H::Node>,
    want_post_join: bool,
) -> Result<WindowPropsResult, H::Error> {
    let qi = h.query_info(q);
    let fqi = h.query_info(f);
    const Q_BLOCKED: u32 = PG_Q_HAS_LIMIT | PG_Q_HAS_OFFSET | PG_Q_HAS_SETOPS | PG_Q_HAS_ROWMARKS | PG_Q_HAS_SRFS;
    if (qi.flags & Q_BLOCKED) != 0 || fqi.having.is_some() {
        return Ok(WindowPropsResult::default());
    }
    let Some(root) = fqi.jointree else { return Ok(WindowPropsResult::default()) };
    let Some(quals) = h.join_info(root).quals else { return Ok(WindowPropsResult::default()) };
    let Some(f0) = h.single_from(root) else { return Ok(WindowPropsResult::default()) };
    let first_from = h.join_info(f0);
    if first_from.kind != PG_NODE_RANGE_TBL_REF || first_from.rti <= 0 || !window_quals_safe(h, quals)? {
        return Ok(WindowPropsResult::default());
    }

    let rti = first_from.rti as u32;
    let mut cur_q = f;
    let mut cur_rti = rti;
    let mut cur_stack = stack.to_vec();
    let mut wrappers = Vec::new();
    let window = loop {
        h.check_stack_and_int()?;
        let Some(sub) = window_input(h, cur_q, cur_rti, &mut cur_stack)? else {
            return Ok(WindowPropsResult::default());
        };
        let sqi = h.query_info(sub);
        const SUB_BAD: u32 = PG_Q_HAS_ROWMARKS | PG_Q_HAS_SETOPS | PG_Q_HAS_LIMIT | PG_Q_HAS_OFFSET;
        if (sqi.flags & PG_Q_SELECT) == 0 || (sqi.flags & SUB_BAD) != 0 || h.contain_volatile(sub)? {
            return Ok(WindowPropsResult::default());
        }
        let Some(fsub) = h.folded_query_cached(folded_cache, sub)? else { return Ok(WindowPropsResult::default()) };
        if (sqi.flags & PG_Q_HAS_WINDOW) != 0 && h.cells(sqi.wclause).len() > 0 {
            break sub;
        }
        let fsub_qi = h.query_info(fsub);
        const WRAP_BAD: u32 = PG_Q_HAS_AGGS
            | PG_Q_HAS_GROUP_CLAUSE
            | PG_Q_HAS_GSETS
            | PG_Q_HAS_WINDOW
            | PG_Q_HAS_DISTINCT
            | PG_Q_HAS_SRFS
            | PG_Q_HAS_SUBLINKS;
        if (sqi.flags & WRAP_BAD) != 0 || fsub_qi.having.is_some() {
            return Ok(WindowPropsResult::default());
        }
        let Some(root) = fsub_qi.jointree else { return Ok(WindowPropsResult::default()) };
        let fsub_j = h.join_info(root);
        let Some(next0) = h.single_from(root) else {
            return Ok(WindowPropsResult::default());
        };
        let next_from = h.join_info(next0);
        if next_from.kind != PG_NODE_RANGE_TBL_REF || next_from.rti <= 0 {
            return Ok(WindowPropsResult::default());
        }
        if let Some(wq) = fsub_j.quals
            && !window_quals_safe(h, wq)?
        {
            return Ok(WindowPropsResult::default());
        }
        cur_rti = next_from.rti as u32;
        wrappers.push((fsub, cur_rti, fsub_j.quals));
        cur_q = fsub;
    };
    if nrtable > 0 && rti > nrtable {
        return Ok(WindowPropsResult::default());
    }
    let full_join = want_post_join && window_over_full_join(h, window, &mut cur_stack, folded_cache)?;
    let mut check = WindowQualsState {
        window,
        wrappers,
        seen_cols: BTreeSet::new(),
        seen_exprs: Vec::new(),
        simple: true,
        pushable: false,
        partition_col: false,
    };
    let mut valid = window_quals_status(h, Some(quals), rti, 0, &mut check)?;
    for i in 0..check.wrappers.len() {
        if !valid {
            break;
        }
        let (_, rti, wq) = check.wrappers[i];
        valid = window_quals_status(h, wq, rti, i + 1, &mut check)?;
    }
    if !valid || check.pushable || (!check.simple && (!full_join || check.partition_col)) {
        return Ok(WindowPropsResult::default());
    }
    let mut rt_flag = RT_UNCOND | if whole { RT_WHOLE } else { 0 };
    if (qi.flags & (PG_Q_HAS_ROWMARKS | PG_Q_HAS_SETOPS)) == 0
        && !h.replaces_targets(qi.tlist)?
        && match qi.having {
            Some(n) => !h.planner_replaces(n)?,
            None => true,
        }
    {
        rt_flag |= RT_UNCOND_W | RT_LOCAL_UNCOND_W;
    }
    Ok(WindowPropsResult { matched: true, post_join_filter: !check.simple, rti, rt_flag })
}
