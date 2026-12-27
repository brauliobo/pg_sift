//! Safe Rust driver for CTE constant folding and query-own-raises orchestration (`src/agg/plan/cte_read_fold.c`).

use crate::pg_ast::{
    PG_Q_HAS_SUBLINKS, PG_RTE_CTE, PG_RTE_FUNCTION, PG_RTE_SEC_QUALS, PG_RTE_SELF_REF,
    PG_RTE_SUBQUERY, PgAstRead, PgPtr, list_ptrs,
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
pub trait CteFoldHost: PgAstRead {
    fn spine_fold_blocked(&mut self, n: PgPtr, depth: i32) -> Result<bool, Self::Error>;
    fn has_user_func(&mut self, n: PgPtr, stop_at_query: bool) -> Result<bool, Self::Error>;
    fn eval_consts_caught(&mut self, n: PgPtr) -> Result<Option<PgPtr>, Self::Error>;
    fn query_fold_list3(&mut self, q: PgPtr) -> Result<PgPtr, Self::Error>;
    fn rte_fold_list5(&mut self, rte: PgPtr) -> Result<PgPtr, Self::Error>;
    fn rte_finish_folded(&mut self, rte: PgPtr, parts: PgPtr) -> Result<PgPtr, Self::Error>;
    fn query_finish_folded(
        &mut self,
        q: PgPtr,
        parts: PgPtr,
        rtes: &[PgPtr],
    ) -> Result<PgPtr, Self::Error>;
    fn rte_has_top_jsonb_srf(&mut self, rte: PgPtr) -> Result<bool, Self::Error>;
    fn own_raises_lookup(
        &mut self,
        cache: PgPtr,
        orig_q: PgPtr,
        flags: u8,
    ) -> Result<Option<(bool, bool)>, Self::Error>;
    fn own_raises_store(
        &mut self,
        cache: PgPtr,
        orig_q: PgPtr,
        flags: u8,
        raises: bool,
        pre_scan: bool,
    ) -> Result<(), Self::Error>;
    fn prepare_own_raises_chk(
        &mut self,
        f: PgPtr,
        rw: PgPtr,
        needs_copy: bool,
        has_dummy_rte: bool,
    ) -> Result<(PgPtr, PgPtr, bool), Self::Error>;
    fn rte_exprs_may_raise(&mut self, no_quals: PgPtr, rte: PgPtr) -> Result<bool, Self::Error>;
    fn own_raises_pre_scan(
        &mut self,
        f: PgPtr,
        chk: PgPtr,
        no_quals: PgPtr,
        rw: PgPtr,
        direct: u32,
        can_prove_quiet: bool,
    ) -> Result<bool, Self::Error>;
    fn own_raises_post_scan(
        &mut self,
        chk: PgPtr,
        skip_tlist: bool,
        rest_only: bool,
        float_fold: bool,
    ) -> Result<bool, Self::Error>;
    fn cleanup_own_raises_chk(
        &mut self,
        chk: PgPtr,
        no_quals: PgPtr,
        free_rtable: bool,
        needs_copy: bool,
    ) -> Result<(), Self::Error>;
}

/// Public entry for `fold_consts` (`sift_cte_fold_consts`, `sift_cte_fold_spine_expr*`).
pub fn run_fold_consts<H: CteFoldHost>(
    h: &mut H,
    n: PgPtr,
    mode: u8,
    depth: i32,
) -> Result<(bool, PgPtr), H::Error> {
    if n.is_null() {
        return Ok((true, n));
    }
    if mode == FOLD_MODE_SPINE && h.spine_fold_blocked(n, depth)? {
        return Ok((false, n));
    }
    if h.has_user_func(n, mode == FOLD_MODE_SPINE)? {
        return Ok((mode == FOLD_MODE_BEST_EFFORT, n));
    }
    match h.eval_consts_caught(n)? {
        Some(out) => Ok((true, out)),
        None => Ok((false, n)),
    }
}

/// Public entry for `sift_cte_folded_query`.
pub fn run_folded_query<H: CteFoldHost>(h: &mut H, q: PgPtr) -> Result<PgPtr, H::Error> {
    let raw_parts = h.query_fold_list3(q)?;
    let (ok, parts) = run_fold_consts(h, raw_parts, FOLD_MODE_REQUIRED, 0)?;
    if !ok {
        return Ok(PgPtr::default());
    }
    let qi = h.query_info(q);
    let mut rtes = Vec::with_capacity(h.list_len(qi.rtable));
    for rte in list_ptrs(h, qi.rtable) {
        let raw_rte_parts = h.rte_fold_list5(rte)?;
        if raw_rte_parts.is_null() {
            rtes.push(rte);
            continue;
        }
        let (rok, fparts) = run_fold_consts(h, raw_rte_parts, FOLD_MODE_REQUIRED, 0)?;
        if !rok {
            return Ok(PgPtr::default());
        }
        rtes.push(h.rte_finish_folded(rte, fparts)?);
    }
    h.query_finish_folded(q, parts, &rtes)
}

fn query_has_top_jsonb_srf<H: CteFoldHost>(h: &mut H, q: PgPtr) -> Result<bool, H::Error> {
    for rte in list_ptrs(h, h.query_info(q).rtable) {
        let ri = h.rte_info(rte);
        if ri.kind == PG_RTE_FUNCTION && h.list_len(ri.aux) == 1 && h.rte_has_top_jsonb_srf(rte)? {
            return Ok(true);
        }
    }
    Ok(false)
}

fn query_needs_own_raises_copy<H: CteFoldHost>(
    h: &mut H,
    q: PgPtr,
) -> Result<(bool, bool), H::Error> {
    let qi = h.query_info(q);
    if (qi.flags & PG_Q_HAS_SUBLINKS) != 0 || query_has_top_jsonb_srf(h, q)? {
        return Ok((true, false));
    }
    let mut has_dummy = false;
    for rte in list_ptrs(h, qi.rtable) {
        let ri = h.rte_info(rte);
        if (ri.flags & PG_RTE_SEC_QUALS) != 0 {
            return Ok((true, has_dummy));
        }
        if ri.kind == PG_RTE_SUBQUERY
            || (ri.kind == PG_RTE_CTE && (ri.flags & PG_RTE_SELF_REF) == 0)
        {
            has_dummy = true;
        }
    }
    Ok((false, has_dummy))
}

/// Public entry for `sift_cte_query_own_raises`.
#[allow(clippy::too_many_arguments)]
pub fn run_query_own_raises<H: CteFoldHost>(
    h: &mut H,
    orig_q: PgPtr,
    f: PgPtr,
    direct: u32,
    rest_covered: bool,
    skip_tlist: bool,
    rest_only: bool,
    where_raises: bool,
    folded_cache: PgPtr,
    rw: PgPtr,
) -> Result<OwnRaisesResult, H::Error> {
    let float_fold = !where_raises && (rest_only || rest_covered);
    let cacheable = direct == 0 && !folded_cache.is_null() && !query_has_top_jsonb_srf(h, f)?;
    let flags = u8::from(skip_tlist) | (u8::from(rest_only) << 1) | (u8::from(float_fold) << 2);
    if cacheable
        && let Some((raises, pre_scan_raises)) = h.own_raises_lookup(folded_cache, orig_q, flags)?
    {
        return Ok(OwnRaisesResult {
            raises,
            pre_scan_raises,
        });
    }
    let (needs_copy, has_dummy_rte) = query_needs_own_raises_copy(h, f)?;
    let (chk, no_quals, free_rtable) =
        h.prepare_own_raises_chk(f, rw, needs_copy, has_dummy_rte)?;
    let mut pre_scan_raises = true;
    let mut raises = false;
    let mut rte_raised = false;
    for rte in list_ptrs(h, h.query_info(chk).rtable) {
        if h.rte_exprs_may_raise(no_quals, rte)? {
            rte_raised = true;
            raises = true;
            break;
        }
    }
    if !rte_raised {
        if h.own_raises_pre_scan(
            f,
            chk,
            no_quals,
            rw,
            direct,
            direct != 0 && rest_covered && !where_raises,
        )? {
            raises = true;
        } else {
            pre_scan_raises = false;
            raises = h.own_raises_post_scan(chk, skip_tlist, rest_only, float_fold)?;
        }
    }
    h.cleanup_own_raises_chk(chk, no_quals, free_rtable, needs_copy)?;
    let res = OwnRaisesResult {
        raises,
        pre_scan_raises,
    };
    if cacheable {
        h.own_raises_store(folded_cache, orig_q, flags, res.raises, res.pre_scan_raises)?;
    }
    Ok(res)
}
