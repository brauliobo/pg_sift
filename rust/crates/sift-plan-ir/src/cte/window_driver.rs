//! Safe Rust driver for window-subquery reader property analysis (`src/agg/plan/cte_read_window.c`).

use std::collections::BTreeSet;

use crate::pg_ast::{
    EC_ALLOW_IS_NULL, EC_ALLOW_NON_HASH_OP, PG_JOIN_FULL, PG_NODE_CONST, PG_NODE_JOIN_EXPR,
    PG_NODE_QUERY, PG_NODE_RANGE_TBL_REF, PG_Q_HAS_AGGS, PG_Q_HAS_DISTINCT, PG_Q_HAS_GROUP_CLAUSE,
    PG_Q_HAS_GSETS, PG_Q_HAS_LIMIT, PG_Q_HAS_OFFSET, PG_Q_HAS_ROWMARKS, PG_Q_HAS_SETOPS,
    PG_Q_HAS_SRFS, PG_Q_HAS_SUBLINKS, PG_Q_HAS_WINDOW, PG_Q_SELECT, PG_RTE_CTE, PG_RTE_LATERAL,
    PG_RTE_SEC_QUALS, PG_RTE_SELF_REF, PG_RTE_SUBQUERY, PgAstRead, PgPtr, RT_LOCAL_UNCOND_W,
    RT_UNCOND, RT_UNCOND_W, RT_WHOLE, find_cte_by_name, list_ptrs, rte_at,
};

/// Result of looking up a `TargetEntry` by `resno`.
#[derive(Copy, Clone, Debug, Default)]
pub struct WinTleInfo {
    pub found: bool,
    pub resjunk: bool,
    pub ressortgroupref: u32,
    pub expr: PgPtr,
}

/// Host callbacks required by `cte_window_driver`.
pub trait CteWindowHost: PgAstRead {
    fn has_outer_ref(&mut self, n: PgPtr) -> Result<bool, Self::Error>;
    fn planner_replaces(&mut self, n: PgPtr) -> Result<bool, Self::Error>;
    fn tle_by_resno(&self, tlist: PgPtr, resno: i16) -> WinTleInfo;
    fn sgc_expr(&mut self, sgc: PgPtr, tlist: PgPtr) -> Result<PgPtr, Self::Error>;
    fn pull_vars(&mut self, n: PgPtr) -> Result<Vec<PgPtr>, Self::Error>;
    fn quals_ec_safe(&mut self, quals: PgPtr, flags: u8) -> Result<bool, Self::Error>;
    fn and_clauses(&mut self, quals: PgPtr) -> Result<Vec<PgPtr>, Self::Error>;
    fn contain_window_func(&mut self, n: PgPtr) -> Result<bool, Self::Error>;
    fn cte_inlined(&mut self, cte: PgPtr) -> Result<bool, Self::Error>;
    fn folded_query_cached(&mut self, cache: PgPtr, q: PgPtr) -> Result<PgPtr, Self::Error>;
}

/// Output of `run_window_subquery_props`.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct WindowPropsResult {
    pub matched: bool,
    pub post_join_filter: bool,
    pub rti: u32,
    pub rt_flag: u8,
}

struct WindowQualsState {
    window: PgPtr,
    wrappers: Vec<PgPtr>,
    wrapper_rtis: Vec<u32>,
    seen_cols: BTreeSet<i16>,
    seen_exprs: Vec<PgPtr>,
    simple: bool,
    pushable: bool,
    partition_col: bool,
}

fn window_quals_safe<H: CteWindowHost>(h: &mut H, quals: PgPtr) -> Result<bool, H::Error> {
    Ok(!h.has_outer_ref(quals)? && !h.planner_replaces(quals)? && !h.contain_volatile(quals)?)
}

fn attno_in_all_window_partitions<H: CteWindowHost>(
    h: &mut H,
    attno: i16,
    sub: PgPtr,
) -> Result<bool, H::Error> {
    if attno <= 0 {
        return Ok(false);
    }
    let qi = h.query_info(sub);
    let te = h.tle_by_resno(qi.tlist, attno);
    if !te.found || te.resjunk {
        return Ok(false);
    }
    for wc in list_ptrs(h, qi.wclause) {
        let mut in_part = false;
        for sgc in list_ptrs(h, h.wc_partition(wc)) {
            let sref = h.sgc_ref(sgc);
            let same = (te.ressortgroupref != 0 && sref == te.ressortgroupref) || {
                let se = h.sgc_expr(sgc, qi.tlist)?;
                h.equal(te.expr, se)?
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
    wraps: &[PgPtr],
    wrap_rtis: &[u32],
    from_wrap: usize,
) -> Result<Option<BTreeSet<i16>>, H::Error> {
    if attno <= 0 {
        return Ok(None);
    }
    let mut cur = BTreeSet::new();
    cur.insert(attno);
    for i in from_wrap..wraps.len() {
        let mut next = BTreeSet::new();
        let tlist = h.query_info(wraps[i]).tlist;
        for &att in &cur {
            let te = h.tle_by_resno(tlist, att);
            if !te.found
                || te.resjunk
                || h.contain_volatile(te.expr)?
                || h.planner_replaces(te.expr)?
                || h.has_outer_ref(te.expr)?
            {
                return Ok(None);
            }
            let vars = h.pull_vars(te.expr)?;
            if vars.is_empty() {
                return Ok(None);
            }
            for vp in vars {
                let wv = h.var_info(vp);
                if wv.levelsup != 0 || wv.varno != wrap_rtis[i] || wv.varattno <= 0 {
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
    quals: PgPtr,
    rti: u32,
    start: usize,
    check: &mut WindowQualsState,
) -> Result<bool, H::Error> {
    check.simple &= h.quals_ec_safe(quals, EC_ALLOW_IS_NULL | EC_ALLOW_NON_HASH_OP)?;
    let clauses = h.and_clauses(quals)?;
    let win_tlist = h.query_info(check.window).tlist;
    for c in clauses {
        if h.node_kind(c) == PG_NODE_CONST {
            continue;
        }
        let vars = h.pull_vars(c)?;
        if vars.is_empty() {
            return Ok(false);
        }
        check.simple &= vars.len() == 1;
        let mut pushable = true;
        for vp in vars {
            let v = h.var_info(vp);
            if v.levelsup != 0 || v.varno != rti {
                return Ok(false);
            }
            let Some(cols) =
                map_var_to_win_cols(h, v.varattno, &check.wrappers, &check.wrapper_rtis, start)?
            else {
                return Ok(false);
            };
            for col in cols {
                let te = h.tle_by_resno(win_tlist, col);
                if !te.found || te.resjunk {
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
    q: PgPtr,
    rti: u32,
    stack: &mut Vec<PgPtr>,
) -> Result<PgPtr, H::Error> {
    let Some(rte) = rte_at(h, q, rti) else {
        return Ok(PgPtr::default());
    };
    let info = h.rte_info(rte);
    if (info.flags & (PG_RTE_SEC_QUALS | PG_RTE_LATERAL)) != 0 {
        return Ok(PgPtr::default());
    }
    let mut sub = PgPtr::default();
    if info.kind == PG_RTE_SUBQUERY {
        sub = info.subquery;
    } else if info.kind == PG_RTE_CTE
        && (info.flags & PG_RTE_SELF_REF) == 0
        && (info.ctelevelsup as usize) < stack.len()
    {
        let owner = stack[info.ctelevelsup as usize];
        if let Some((cte, ci)) = find_cte_by_name(h, owner, &info.ctename)
            && h.cte_inlined(cte)?
            && h.node_kind(ci.ctequery) == PG_NODE_QUERY
        {
            sub = ci.ctequery;
            stack.drain(0..info.ctelevelsup as usize);
        }
    }
    if !sub.is_null() {
        stack.insert(0, sub);
    }
    Ok(sub)
}

fn window_over_full_join<H: CteWindowHost>(
    h: &mut H,
    q: PgPtr,
    stack: &mut Vec<PgPtr>,
    folded_cache: PgPtr,
) -> Result<bool, H::Error> {
    h.check_stack_and_int()?;
    if q.is_null() {
        return Ok(false);
    }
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
    let fq = h.folded_query_cached(folded_cache, q)?;
    if fq.is_null() {
        return Ok(false);
    }
    let fqi = h.query_info(fq);
    if !fqi.having.is_null() || fqi.jointree.is_null() {
        return Ok(false);
    }
    let fj = h.join_info(fqi.jointree);
    if h.list_len(fj.a) != 1 {
        return Ok(false);
    }
    if !fj.quals.is_null() {
        if (qi.flags & PG_Q_HAS_WINDOW) != 0 {
            return Ok(false);
        }
        return Ok(
            run_window_subquery_props_inner(h, q, fq, stack, false, 0, folded_cache, true)?.matched,
        );
    }
    let from = h.list_nth(fj.a, 0);
    let from_j = h.join_info(from);
    if from_j.kind == PG_NODE_JOIN_EXPR {
        return Ok(from_j.jtype == PG_JOIN_FULL);
    }
    if from_j.kind == PG_NODE_RANGE_TBL_REF && from_j.rti > 0 {
        let sub = window_input(h, q, from_j.rti as u32, stack)?;
        return window_over_full_join(h, sub, stack, folded_cache);
    }
    Ok(false)
}

#[allow(clippy::too_many_arguments)]
fn run_window_subquery_props_inner<H: CteWindowHost>(
    h: &mut H,
    q: PgPtr,
    f: PgPtr,
    stack: &[PgPtr],
    whole: bool,
    nrtable: u32,
    folded_cache: PgPtr,
    want_post_join: bool,
) -> Result<WindowPropsResult, H::Error> {
    let qi = h.query_info(q);
    let fqi = h.query_info(f);
    const Q_BLOCKED: u32 =
        PG_Q_HAS_LIMIT | PG_Q_HAS_OFFSET | PG_Q_HAS_SETOPS | PG_Q_HAS_ROWMARKS | PG_Q_HAS_SRFS;
    if (qi.flags & Q_BLOCKED) != 0 || !fqi.having.is_null() || fqi.jointree.is_null() {
        return Ok(WindowPropsResult::default());
    }
    let fj = h.join_info(fqi.jointree);
    if fj.quals.is_null() || h.list_len(fj.a) != 1 {
        return Ok(WindowPropsResult::default());
    }
    let first_from = h.join_info(h.list_nth(fj.a, 0));
    if first_from.kind != PG_NODE_RANGE_TBL_REF
        || first_from.rti <= 0
        || !window_quals_safe(h, fj.quals)?
    {
        return Ok(WindowPropsResult::default());
    }

    let rti = first_from.rti as u32;
    let mut cur_q = f;
    let mut cur_rti = rti;
    let mut cur_stack = stack.to_vec();
    let mut full_join = false;
    let mut check = WindowQualsState {
        window: PgPtr::default(),
        wrappers: Vec::new(),
        wrapper_rtis: Vec::new(),
        seen_cols: BTreeSet::new(),
        seen_exprs: Vec::new(),
        simple: true,
        pushable: false,
        partition_col: false,
    };

    while cur_rti >= 1 && (cur_rti as usize) <= h.list_len(h.query_info(cur_q).rtable) {
        h.check_stack_and_int()?;
        let sub = window_input(h, cur_q, cur_rti, &mut cur_stack)?;
        if sub.is_null() {
            break;
        }
        let sqi = h.query_info(sub);
        const SUB_BAD: u32 = PG_Q_HAS_ROWMARKS | PG_Q_HAS_SETOPS | PG_Q_HAS_LIMIT | PG_Q_HAS_OFFSET;
        if (sqi.flags & PG_Q_SELECT) == 0
            || (sqi.flags & SUB_BAD) != 0
            || h.contain_volatile(sub)?
        {
            break;
        }
        let fsub = h.folded_query_cached(folded_cache, sub)?;
        if fsub.is_null() {
            break;
        }
        if (sqi.flags & PG_Q_HAS_WINDOW) != 0 && h.list_len(sqi.wclause) > 0 {
            check.window = sub;
            full_join =
                want_post_join && window_over_full_join(h, sub, &mut cur_stack, folded_cache)?;
            break;
        }
        let fsub_qi = h.query_info(fsub);
        const WRAP_BAD: u32 = PG_Q_HAS_AGGS
            | PG_Q_HAS_GROUP_CLAUSE
            | PG_Q_HAS_GSETS
            | PG_Q_HAS_WINDOW
            | PG_Q_HAS_DISTINCT
            | PG_Q_HAS_SRFS
            | PG_Q_HAS_SUBLINKS;
        if (sqi.flags & WRAP_BAD) != 0 || !fsub_qi.having.is_null() || fsub_qi.jointree.is_null() {
            break;
        }
        let fsub_j = h.join_info(fsub_qi.jointree);
        if h.list_len(fsub_j.a) != 1 {
            break;
        }
        let next_from = h.join_info(h.list_nth(fsub_j.a, 0));
        if next_from.kind != PG_NODE_RANGE_TBL_REF || next_from.rti <= 0 {
            break;
        }
        if !fsub_j.quals.is_null() && !window_quals_safe(h, fsub_j.quals)? {
            break;
        }
        cur_rti = next_from.rti as u32;
        check.wrappers.push(fsub);
        check.wrapper_rtis.push(cur_rti);
        cur_q = fsub;
    }

    if check.window.is_null() || (nrtable > 0 && (rti < 1 || rti > nrtable)) {
        return Ok(WindowPropsResult::default());
    }
    let mut valid = window_quals_status(h, fj.quals, rti, 0, &mut check)?;
    for i in 0..check.wrappers.len() {
        if !valid {
            break;
        }
        let wq = h.join_info(h.query_info(check.wrappers[i]).jointree).quals;
        valid = window_quals_status(h, wq, check.wrapper_rtis[i], i + 1, &mut check)?;
    }
    if !valid || check.pushable || (!check.simple && (!full_join || check.partition_col)) {
        return Ok(WindowPropsResult::default());
    }
    let mut rt_flag = RT_UNCOND | if whole { RT_WHOLE } else { 0 };
    if (qi.flags & (PG_Q_HAS_ROWMARKS | PG_Q_HAS_SETOPS)) == 0
        && !h.planner_replaces(qi.tlist)?
        && !h.planner_replaces(qi.having)?
    {
        rt_flag |= RT_UNCOND_W | RT_LOCAL_UNCOND_W;
    }
    Ok(WindowPropsResult {
        matched: true,
        post_join_filter: !check.simple,
        rti,
        rt_flag,
    })
}

/// Public entry for `sift_cte_window_subquery_props`.
#[allow(clippy::too_many_arguments)]
pub fn run_window_subquery_props<H: CteWindowHost>(
    h: &mut H,
    q: PgPtr,
    f: PgPtr,
    stack_list: PgPtr,
    whole: bool,
    nrtable: u32,
    folded_cache: PgPtr,
    want_post_join: bool,
) -> Result<WindowPropsResult, H::Error> {
    let stack = list_ptrs(h, stack_list);
    run_window_subquery_props_inner(
        h,
        q,
        f,
        &stack,
        whole,
        nrtable,
        folded_cache,
        want_post_join,
    )
}
