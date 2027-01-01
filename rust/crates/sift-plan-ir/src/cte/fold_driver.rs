//! Safe Rust driver for CTE constant folding and query-own-raises orchestration (`src/agg/plan/cte_read_fold.c`).

use crate::pg_ast::{
    PG_Q_HAS_SUBLINKS, PG_RTE_CTE, PG_RTE_FUNCTION, PG_RTE_SEC_QUALS, PG_RTE_SELF_REF, PG_RTE_SUBQUERY, QueryTree,
};

/// Fold mode matching `FoldMode` in `src/agg/plan/cte_read_fold.c`.
pub(crate) const FOLD_MODE_BEST_EFFORT: u8 = 0;
pub(crate) const FOLD_MODE_REQUIRED: u8 = 1;
pub(crate) const FOLD_MODE_SPINE: u8 = 2;

/// Output of `run_query_own_raises`.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct OwnRaisesResult {
    pub raises: bool,
    pub pre_scan_raises: bool,
}

/// Host callbacks required by `cte_fold_driver`.
pub trait CteFoldHost: QueryTree {
    type Cache: Copy;
    type Context;
    type Check;

    fn spine_fold_blocked(&mut self, n: Self::Node, depth: i32) -> Result<bool, Self::Error>;
    fn has_user_func(&mut self, n: Self::Node, stop_at_query: bool) -> Result<bool, Self::Error>;
    fn eval_consts_caught(&mut self, n: Self::Node) -> Result<Option<Option<Self::Node>>, Self::Error>;
    fn query_fold_list3(&mut self, q: Self::Node) -> Result<Self::Node, Self::Error>;
    fn rte_fold_list5(&mut self, rte: Self::Node) -> Result<Option<Self::Node>, Self::Error>;
    fn rte_finish_folded(&mut self, rte: Self::Node, parts: Self::Node) -> Result<Self::Node, Self::Error>;
    fn query_finish_folded(
        &mut self,
        q: Self::Node,
        parts: Self::Node,
        rtes: &[Self::Node],
    ) -> Result<Self::Node, Self::Error>;
    fn rte_has_top_jsonb_srf(&mut self, rte: Self::Node) -> Result<bool, Self::Error>;
    fn own_raises_lookup(
        &mut self,
        cache: Self::Cache,
        orig_q: Self::Node,
        flags: u8,
    ) -> Result<Option<(bool, bool)>, Self::Error>;
    fn own_raises_store(
        &mut self,
        cache: Self::Cache,
        orig_q: Self::Node,
        flags: u8,
        raises: bool,
        pre_scan: bool,
    ) -> Result<(), Self::Error>;
    fn prepare_own_raises_chk(
        &mut self,
        f: Self::Node,
        rw: &Self::Context,
        needs_copy: bool,
        has_dummy_rte: bool,
    ) -> Result<Self::Check, Self::Error>;
    fn rte_exprs_may_raise(&mut self, check: &Self::Check) -> Result<bool, Self::Error>;
    fn own_raises_pre_scan(
        &mut self,
        f: Self::Node,
        check: &Self::Check,
        rw: &Self::Context,
        direct: u32,
        can_prove_quiet: bool,
    ) -> Result<bool, Self::Error>;
    fn own_raises_post_scan(
        &mut self,
        check: &Self::Check,
        skip_tlist: bool,
        rest_only: bool,
        float_fold: bool,
    ) -> Result<bool, Self::Error>;
    fn cleanup_own_raises_chk(&mut self, check: Self::Check) -> Result<(), Self::Error>;
}

/// Public entry for `fold_consts` (`sift_cte_fold_consts`, `sift_cte_fold_spine_expr*`).
pub fn run_fold_consts<H: CteFoldHost>(
    h: &mut H,
    n: Option<H::Node>,
    mode: u8,
    depth: i32,
) -> Result<(bool, Option<H::Node>), H::Error> {
    let Some(n) = n else { return Ok((true, None)) };
    if mode == FOLD_MODE_SPINE && h.spine_fold_blocked(n, depth)? {
        return Ok((false, Some(n)));
    }
    if h.has_user_func(n, mode == FOLD_MODE_SPINE)? {
        return Ok((mode == FOLD_MODE_BEST_EFFORT, Some(n)));
    }
    match h.eval_consts_caught(n)? {
        Some(out) => Ok((true, out)),
        None => Ok((false, Some(n))),
    }
}

/// Public entry for `sift_cte_folded_query`.
pub fn run_folded_query<H: CteFoldHost>(h: &mut H, q: H::Node) -> Result<Option<H::Node>, H::Error> {
    let raw_parts = h.query_fold_list3(q)?;
    let (true, Some(parts)) = run_fold_consts(h, Some(raw_parts), FOLD_MODE_REQUIRED, 0)? else { return Ok(None) };
    let qi = h.query_info(q);
    let mut rtes = Vec::with_capacity(h.cells(qi.rtable).len());
    for rte in h.cells(qi.rtable).flatten() {
        let raw_rte_parts = h.rte_fold_list5(rte)?;
        if raw_rte_parts.is_none() {
            rtes.push(rte);
            continue;
        }
        let (true, Some(fparts)) = run_fold_consts(h, raw_rte_parts, FOLD_MODE_REQUIRED, 0)? else { return Ok(None) };
        rtes.push(h.rte_finish_folded(rte, fparts)?);
    }
    h.query_finish_folded(q, parts, &rtes).map(Some)
}

fn query_has_top_jsonb_srf<H: CteFoldHost>(h: &mut H, q: H::Node) -> Result<bool, H::Error> {
    for rte in h.cells(h.query_info(q).rtable).flatten() {
        let ri = h.rte_info(rte);
        if ri.kind == PG_RTE_FUNCTION && h.cells(ri.aux).len() == 1 && h.rte_has_top_jsonb_srf(rte)? {
            return Ok(true);
        }
    }
    Ok(false)
}

fn query_needs_own_raises_copy<H: CteFoldHost>(h: &mut H, q: H::Node) -> Result<(bool, bool), H::Error> {
    let qi = h.query_info(q);
    if (qi.flags & PG_Q_HAS_SUBLINKS) != 0 || query_has_top_jsonb_srf(h, q)? {
        return Ok((true, false));
    }
    let mut has_dummy = false;
    for rte in h.cells(qi.rtable).flatten() {
        let ri = h.rte_info(rte);
        if (ri.flags & PG_RTE_SEC_QUALS) != 0 {
            return Ok((true, has_dummy));
        }
        if ri.kind == PG_RTE_SUBQUERY || (ri.kind == PG_RTE_CTE && (ri.flags & PG_RTE_SELF_REF) == 0) {
            has_dummy = true;
        }
    }
    Ok((false, has_dummy))
}

/// Public entry for `sift_cte_query_own_raises`.
pub fn run_query_own_raises<H: CteFoldHost>(
    h: &mut H,
    orig_q: H::Node,
    f: H::Node,
    direct: u32,
    rest_covered: bool,
    skip_tlist: bool,
    rest_only: bool,
    where_raises: bool,
    folded_cache: Option<H::Cache>,
    rw: &H::Context,
) -> Result<OwnRaisesResult, H::Error> {
    let float_fold = !where_raises && (rest_only || rest_covered);
    let cache =
        if direct == 0 && folded_cache.is_some() && !query_has_top_jsonb_srf(h, f)? { folded_cache } else { None };
    let flags = u8::from(skip_tlist) | (u8::from(rest_only) << 1) | (u8::from(float_fold) << 2);
    if let Some(cache) = cache
        && let Some((raises, pre_scan_raises)) = h.own_raises_lookup(cache, orig_q, flags)?
    {
        return Ok(OwnRaisesResult { raises, pre_scan_raises });
    }
    let (needs_copy, has_dummy_rte) = query_needs_own_raises_copy(h, f)?;
    let check = h.prepare_own_raises_chk(f, rw, needs_copy, has_dummy_rte)?;
    let pre_scan_raises = h.rte_exprs_may_raise(&check)?
        || h.own_raises_pre_scan(f, &check, rw, direct, direct != 0 && rest_covered && !where_raises)?;
    let raises = pre_scan_raises || h.own_raises_post_scan(&check, skip_tlist, rest_only, float_fold)?;
    h.cleanup_own_raises_chk(check)?;
    let res = OwnRaisesResult { raises, pre_scan_raises };
    if let Some(cache) = cache {
        h.own_raises_store(cache, orig_q, flags, raises, pre_scan_raises)?;
    }
    Ok(res)
}
