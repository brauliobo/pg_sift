//! Safe Rust plan-tree raising, unconditional-execution, and lookup-skip safety engine
//! (`src/agg/fuse/safety_plan.c`).

use std::collections::{BTreeMap, BTreeSet};

use sift_host::SiftError;

/// Opaque PG `Plan *` or `List *` handle (`0` = null).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq, Hash, Ord, PartialOrd)]
pub struct PlanId(pub u64);

/// First normal user-defined PG OID (`FirstNormalObjectId`).
pub(crate) const FPLAN_FIRST_NORMAL_OID: u32 = 16384;

pub const FPK_RESULT: u8 = 1;
pub const FPK_HASHJOIN: u8 = 2;
pub(crate) const FPK_MERGEJOIN: u8 = 3;
pub(crate) const FPK_NESTLOOP: u8 = 4;
pub const FPK_SCAN_BASIC: u8 = 5;
pub(crate) const FPK_BITMAP_BOOL: u8 = 6;
pub(crate) const FPK_LIMIT: u8 = 7;
pub const FPK_SINGLE_CHILD: u8 = 8;
pub(crate) const FPK_AGG: u8 = 9;
pub(crate) const FPK_GROUP_OR_SETOP: u8 = 10;
pub(crate) const FPK_SUBQUERY_SCAN: u8 = 11;
pub const FPK_CTE_SCAN: u8 = 12;
pub const FPK_APPEND: u8 = 13;
pub(crate) const FPK_MERGE_APPEND: u8 = 14;
pub const FPK_CUSTOM_SCAN: u8 = 15;
pub const FPK_MATERIAL: u8 = 16;
pub(crate) const FPK_SAFE_OTHER: u8 = 17;

/// Bit flags on `PlanNodeView.flags`.
pub(crate) const FPF_HEADER_UNSAFE: u32 = 1 << 0;
pub const FPF_SELF_UNSAFE: u32 = 1 << 1;
pub const FPF_HAS_PART_PRUNE: u32 = 1 << 2;
pub const FPF_IS_JOIN_FULL: u32 = 1 << 3;
pub(crate) const FPF_IS_JOIN_INNER: u32 = 1 << 4;
pub(crate) const FPF_IS_TWO_LEVEL: u32 = 1 << 5;
pub(crate) const FPF_IS_DISTINCT_ON: u32 = 1 << 6;
pub(crate) const FPF_HAS_ARM: u32 = 1 << 7;
pub(crate) const FPF_HAS_AGG_SPEC: u32 = 1 << 8;
pub(crate) const FPF_HAS_CUSTOM_PRIV: u32 = 1 << 9;
pub(crate) const FPF_CUSTOM_VOL_BAD: u32 = 1 << 10;
pub(crate) const FPF_CUSTOM_TLIST_BAD: u32 = 1 << 11;
pub(crate) const FPF_EXT_PARAM_NONEMPTY: u32 = 1 << 12;
pub(crate) const FPF_QUAL_OR_INIT_NONEMPTY: u32 = 1 << 13;
pub(crate) const FPF_TLIST_QUIET: u32 = 1 << 14;
pub(crate) const FPF_RESCONST_NONNULL: u32 = 1 << 15;
pub(crate) const FPF_UNCOND_HDR_UNSAFE: u32 = 1 << 16;
pub(crate) const FPF_UNCOND_JOIN_BAD: u32 = 1 << 17;
pub(crate) const FPF_KEYS_BAD: u32 = 1 << 18;
pub(crate) const FPF_NEST_PARAMS_BAD: u32 = 1 << 19;
pub(crate) const FPF_INNER_PARAMS_COVERED: u32 = 1 << 20;
pub(crate) const FPF_IS_SORT_SIMPLE: u32 = 1 << 21;
pub const FPF_IS_QUIET_CUSTOM: u32 = 1 << 22;

/// Inspected view of a single PG `Plan` node.
#[derive(Copy, Clone, Debug, Default)]
pub struct PlanNodeView {
    pub kind: u8,
    pub arm_raise_mask: u8,
    pub flags: u32,
    pub cte_id: i32,
    pub two_ndims: i32,
    pub left: PlanId,
    pub right: PlanId,
    pub subplan: PlanId,
    pub list: PlanId,
    pub list_len: usize,
    pub init_list: PlanId,
    pub init_len: usize,
}

/// Inspected view of a `SubPlan` entry in `plan->initPlan`.
#[derive(Copy, Clone, Debug, Default)]
pub struct InitPlanView {
    pub kind_ok: bool,
    pub use_hash_table: bool,
    pub expr_raises: bool,
    pub subplan: PlanId,
}

/// Safe host trait bridging PG `Plan` inspection to `sift-ht::fuse_plan`.
pub trait FusePlanHost {
    fn inspect_plan(
        &mut self,
        plan: PlanId,
        reject_volatile: bool,
        allow_cte_subplan: bool,
    ) -> Result<PlanNodeView, SiftError>;
    fn inspect_init(&mut self, list: PlanId, idx: usize) -> Result<InitPlanView, SiftError>;
    fn list_plan(&mut self, list: PlanId, idx: usize) -> Result<PlanId, SiftError>;
    fn cte_subplan(&mut self, cte_id: i32) -> Result<PlanId, SiftError>;
    fn custom_spec_raises(
        &mut self,
        plan: PlanId,
        target_mask: u8,
    ) -> Result<(bool, bool), SiftError>;
    fn two_level_raises(
        &mut self,
        plan: PlanId,
        target_mask: u8,
        dim_idx: i32,
    ) -> Result<bool, SiftError>;
    fn agg_chain_sort_cols_bad(&mut self, agg: PlanId, sort: PlanId) -> Result<bool, SiftError>;
    fn probe_spec_raises(&mut self, keys_cs: PlanId) -> Result<bool, SiftError>;
}

/// Checks whether a built-in window/sort/hash operator OID and function OID are safe.
#[inline]
pub const fn fuse_win_op_raises(op: u32, fn_oid: u32) -> bool {
    op == 0 || op >= FPLAN_FIRST_NORMAL_OID || fn_oid == 0 || fn_oid >= FPLAN_FIRST_NORMAL_OID
}

#[derive(Debug)]
pub struct FuseIndexMetaRaisesArgs<'a0, 'a1> {
    pub index_valid: bool,
    pub is_sift_col: bool,
    pub relam: u32,
    pub has_exprs: bool,
    pub has_pred: bool,
    pub indnkeyatts: i32,
    pub indnatts: i32,
    pub indclasses: &'a0 [u32],
    pub att_bad: &'a1 [bool],
}
/// Validates catalog metadata of an index OID for `index_oid_may_raise`.
pub fn fuse_index_meta_raises(
    FuseIndexMetaRaisesArgs {
        index_valid,
        is_sift_col,
        relam,
        has_exprs,
        has_pred,
        indnkeyatts,
        indnatts,
        indclasses,
        att_bad,
    }: FuseIndexMetaRaisesArgs<'_, '_>,
) -> bool {
    if !index_valid || relam == 0 || (relam >= FPLAN_FIRST_NORMAL_OID && !is_sift_col) {
        return true;
    }
    if is_sift_col && (has_exprs || has_pred) {
        return true;
    }
    if indnkeyatts <= 0 || indnatts < indnkeyatts || (indclasses.len() as i32) < indnkeyatts {
        return true;
    }
    if indclasses
        .iter()
        .any(|&cls| cls == 0 || (cls >= FPLAN_FIRST_NORMAL_OID && !is_sift_col))
    {
        return true;
    }
    (att_bad.len() as i32) < indnatts || att_bad.iter().any(|&b| b)
}

/// Stateful plan-tree safety walker (mirrors `PlanRaiseWalk` in `agg/fuse/ffi.h`).
#[derive(Debug, Default)]
pub struct FusePlanWalker {
    pub target_mask: u8,
    pub reject_volatile: bool,
    pub allow_cte_subplan: bool,
    visiting: BTreeSet<i32>,
    memo_zero: BTreeMap<i32, bool>,
    memo_target: BTreeMap<i32, bool>,
}

const MAX_PLAN_DEPTH: usize = 256;

impl FusePlanWalker {
    pub fn new(target_mask: u8, reject_volatile: bool, allow_cte_subplan: bool) -> Self {
        Self {
            target_mask,
            reject_volatile,
            allow_cte_subplan,
            visiting: BTreeSet::new(),
            memo_zero: BTreeMap::new(),
            memo_target: BTreeMap::new(),
        }
    }

    fn initplans_may_raise<H: FusePlanHost>(
        &mut self,
        h: &mut H,
        list: PlanId,
        len: usize,
        depth: usize,
    ) -> Result<bool, SiftError> {
        for i in 0..len {
            let sp = h.inspect_init(list, i)?;
            if !sp.kind_ok
                || sp.use_hash_table
                || sp.expr_raises
                || sp.subplan.0 == 0
                || self.plan_may_raise_rec(h, sp.subplan, 0, depth + 1)?
            {
                return Ok(true);
            }
        }
        Ok(false)
    }

    fn plan_list_may_raise<H: FusePlanHost>(
        &mut self,
        h: &mut H,
        list: PlanId,
        len: usize,
        target_mask: u8,
        depth: usize,
    ) -> Result<bool, SiftError> {
        for i in 0..len {
            let child = h.list_plan(list, i)?;
            if self.plan_may_raise_rec(h, child, target_mask, depth + 1)? {
                return Ok(true);
            }
        }
        Ok(false)
    }

    fn agg_chain_may_raise<H: FusePlanHost>(
        &mut self,
        h: &mut H,
        agg_plan: PlanId,
        chain_list: PlanId,
        chain_len: usize,
        target_mask: u8,
        depth: usize,
    ) -> Result<bool, SiftError> {
        for i in 0..chain_len {
            let ch_id = h.list_plan(chain_list, i)?;
            let ch = h.inspect_plan(ch_id, self.reject_volatile, self.allow_cte_subplan)?;
            if ch.kind != FPK_AGG
                || (ch.flags & FPF_HEADER_UNSAFE) != 0
                || ch.right.0 != 0
                || ch.list_len != 0
                || self.initplans_may_raise(h, ch.init_list, ch.init_len, depth + 1)?
                || h.agg_chain_sort_cols_bad(agg_plan, ch_id)?
            {
                return Ok(true);
            }
            if ch.left.0 == 0 {
                continue;
            }
            let lt = h.inspect_plan(ch.left, self.reject_volatile, self.allow_cte_subplan)?;
            let raises = if (lt.flags & FPF_IS_SORT_SIMPLE) != 0 {
                h.agg_chain_sort_cols_bad(agg_plan, ch.left)?
            } else {
                self.plan_may_raise_rec(h, ch.left, target_mask, depth + 1)?
            };
            if raises {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// Evaluates `sift_agg_fuse_plan_may_raise` for `plan`.
    pub fn plan_may_raise<H: FusePlanHost>(
        &mut self,
        h: &mut H,
        plan: PlanId,
        target_mask: u8,
    ) -> Result<bool, SiftError> {
        self.plan_may_raise_rec(h, plan, target_mask, 0)
    }

    fn plan_may_raise_rec<H: FusePlanHost>(
        &mut self,
        h: &mut H,
        plan: PlanId,
        target_mask: u8,
        depth: usize,
    ) -> Result<bool, SiftError> {
        if plan.0 == 0 {
            return Ok(false);
        }
        if depth > MAX_PLAN_DEPTH {
            return Ok(true);
        }
        let n = h.inspect_plan(plan, self.reject_volatile, self.allow_cte_subplan)?;
        if (n.flags & FPF_HEADER_UNSAFE) != 0
            || self.initplans_may_raise(h, n.init_list, n.init_len, depth + 1)?
        {
            return Ok(true);
        }
        let mut raises = (n.flags & FPF_SELF_UNSAFE) != 0;
        match n.kind {
            FPK_RESULT | FPK_HASHJOIN | FPK_MERGEJOIN | FPK_NESTLOOP | FPK_SCAN_BASIC
            | FPK_LIMIT | FPK_SINGLE_CHILD | FPK_GROUP_OR_SETOP | FPK_MATERIAL | FPK_SAFE_OTHER => {
            }
            FPK_BITMAP_BOOL => {
                raises = raises
                    || self.plan_list_may_raise(h, n.list, n.list_len, target_mask, depth + 1)?;
            }
            FPK_AGG => {
                raises = raises
                    || self.agg_chain_may_raise(
                        h,
                        plan,
                        n.list,
                        n.list_len,
                        target_mask,
                        depth + 1,
                    )?;
            }
            FPK_SUBQUERY_SCAN => {
                raises = raises || self.plan_may_raise_rec(h, n.subplan, target_mask, depth + 1)?;
            }
            FPK_CTE_SCAN => {
                let id = n.cte_id;
                let sub = h.cte_subplan(id)?;
                if id < 1 || sub.0 == 0 || self.visiting.contains(&id) {
                    return Ok(true);
                }
                let use_zero = target_mask == 0;
                let use_tgt = target_mask != 0 && target_mask == self.target_mask;
                if use_zero && let Some(&cached) = self.memo_zero.get(&id) {
                    return Ok(cached);
                }
                if use_tgt && let Some(&cached) = self.memo_target.get(&id) {
                    return Ok(cached);
                }
                self.visiting.insert(id);
                let sub_raises = self.plan_may_raise_rec(h, sub, target_mask, depth + 1)?;
                self.visiting.remove(&id);
                if use_zero {
                    self.memo_zero.insert(id, sub_raises);
                } else if use_tgt {
                    self.memo_target.insert(id, sub_raises);
                }
                raises = raises || sub_raises;
            }
            FPK_APPEND | FPK_MERGE_APPEND => {
                if (n.flags & FPF_HAS_PART_PRUNE) != 0 {
                    return Ok(true);
                }
                raises = raises
                    || self.plan_list_may_raise(h, n.list, n.list_len, target_mask, depth + 1)?;
            }
            FPK_CUSTOM_SCAN => {
                if (n.flags & FPF_IS_DISTINCT_ON) != 0 {
                    raises =
                        raises || self.plan_may_raise_rec(h, n.subplan, target_mask, depth + 1)?;
                } else {
                    if self.reject_volatile && (n.flags & FPF_CUSTOM_VOL_BAD) != 0 {
                        return Ok(true);
                    }
                    if (n.flags & FPF_HAS_ARM) != 0 {
                        return Ok((n.arm_raise_mask & !target_mask) != 0);
                    }
                    if (n.flags & FPF_CUSTOM_TLIST_BAD) != 0 {
                        return Ok(true);
                    }
                    let (cs_raises, skip_kids) = if (n.flags & FPF_HAS_AGG_SPEC) != 0
                        && (n.flags & FPF_HAS_CUSTOM_PRIV) != 0
                    {
                        h.custom_spec_raises(plan, target_mask)?
                    } else if (n.flags & FPF_IS_TWO_LEVEL) != 0 {
                        (h.two_level_raises(plan, target_mask, -1)?, false)
                    } else if (n.flags & FPF_IS_QUIET_CUSTOM) != 0 {
                        (false, false)
                    } else {
                        return Ok(true);
                    };
                    raises = cs_raises;
                    if !raises && !skip_kids {
                        raises = self.plan_list_may_raise(
                            h,
                            n.list,
                            n.list_len,
                            target_mask,
                            depth + 1,
                        )?;
                    }
                }
            }
            _ => return Ok(true),
        }
        if raises {
            return Ok(true);
        }
        if self.plan_may_raise_rec(h, n.left, target_mask, depth + 1)? {
            return Ok(true);
        }
        self.plan_may_raise_rec(h, n.right, target_mask, depth + 1)
    }

    /// Evaluates `sift_agg_fuse_plan_exec_unconditional`.
    pub fn plan_exec_unconditional<H: FusePlanHost>(
        &mut self,
        h: &mut H,
        plan: PlanId,
        target: PlanId,
        target_mask: u8,
        check_siblings: bool,
    ) -> Result<bool, SiftError> {
        self.exec_uncond_rec(h, plan, target, target_mask, check_siblings, 0)
    }

    fn exec_uncond_list<H: FusePlanHost>(
        &mut self,
        h: &mut H,
        list: PlanId,
        start: usize,
        count: usize,
        target: PlanId,
        target_mask: u8,
        check_siblings: bool,
        depth: usize,
        mut pre_item_raises: impl FnMut(&mut H, usize) -> Result<bool, SiftError>,
        mut post_item_raises: impl FnMut(&mut H, usize) -> Result<bool, SiftError>,
    ) -> Result<Option<bool>, SiftError> {
        for idx in 0..count {
            if check_siblings && pre_item_raises(h, idx)? {
                return Ok(Some(false));
            }
            let child = h.list_plan(list, start + idx)?;
            if self.exec_uncond_rec(h, child, target, target_mask, check_siblings, depth + 1)? {
                return Ok(Some(true));
            }
            if check_siblings
                && (self.plan_may_raise_rec(h, child, target_mask, depth + 1)?
                    || post_item_raises(h, idx)?)
            {
                return Ok(Some(false));
            }
        }
        Ok(None)
    }

    fn exec_uncond_rec<H: FusePlanHost>(
        &mut self,
        h: &mut H,
        plan: PlanId,
        target: PlanId,
        target_mask: u8,
        check_siblings: bool,
        depth: usize,
    ) -> Result<bool, SiftError> {
        if plan.0 == 0 || depth > MAX_PLAN_DEPTH {
            return Ok(false);
        }
        if plan == target {
            return Ok(true);
        }
        let n = h.inspect_plan(plan, false, self.allow_cte_subplan)?;
        if (n.flags & FPF_UNCOND_HDR_UNSAFE) != 0
            || self.initplans_may_raise(h, n.init_list, n.init_len, depth + 1)?
        {
            return Ok(false);
        }
        match n.kind {
            FPK_RESULT => Ok((n.flags & FPF_RESCONST_NONNULL) == 0
                && self.exec_uncond_rec(
                    h,
                    n.left,
                    target,
                    target_mask,
                    check_siblings,
                    depth + 1,
                )?),
            FPK_SUBQUERY_SCAN => {
                self.exec_uncond_rec(h, n.subplan, target, target_mask, check_siblings, depth + 1)
            }
            FPK_SINGLE_CHILD => Ok((n.flags & FPF_SELF_UNSAFE) == 0
                && self.exec_uncond_rec(
                    h,
                    n.left,
                    target,
                    target_mask,
                    check_siblings,
                    depth + 1,
                )?),
            FPK_AGG => {
                if (n.flags & FPF_SELF_UNSAFE) != 0
                    || self.agg_chain_may_raise(
                        h,
                        plan,
                        n.list,
                        n.list_len,
                        target_mask,
                        depth + 1,
                    )?
                {
                    return Ok(false);
                }
                self.exec_uncond_rec(h, n.left, target, target_mask, check_siblings, depth + 1)
            }
            FPK_MATERIAL => {
                self.exec_uncond_rec(h, n.left, target, target_mask, check_siblings, depth + 1)
            }
            FPK_APPEND | FPK_MERGE_APPEND => {
                if (n.flags & FPF_HAS_PART_PRUNE) != 0
                    || (n.kind == FPK_MERGE_APPEND && (n.flags & FPF_SELF_UNSAFE) != 0)
                {
                    return Ok(false);
                }
                Ok(self
                    .exec_uncond_list(
                        h,
                        n.list,
                        0,
                        n.list_len,
                        target,
                        target_mask,
                        check_siblings,
                        depth,
                        |_, _| Ok(false),
                        |_, _| Ok(false),
                    )?
                    .unwrap_or(false))
            }
            FPK_MERGEJOIN | FPK_HASHJOIN => {
                if (n.flags & FPF_IS_JOIN_FULL) == 0 || (n.flags & FPF_UNCOND_JOIN_BAD) != 0 {
                    return Ok(false);
                }
                if self.exec_uncond_rec(
                    h,
                    n.left,
                    target,
                    target_mask,
                    check_siblings,
                    depth + 1,
                )? && (!check_siblings
                    || !self.plan_may_raise_rec(h, n.right, target_mask, depth + 1)?)
                {
                    return Ok(true);
                }
                Ok(self.exec_uncond_rec(
                    h,
                    n.right,
                    target,
                    target_mask,
                    check_siblings,
                    depth + 1,
                )? && (!check_siblings
                    || !self.plan_may_raise_rec(h, n.left, target_mask, depth + 1)?))
            }
            FPK_CUSTOM_SCAN => {
                if (n.flags & FPF_IS_TWO_LEVEL) == 0 {
                    return Ok(false);
                }
                let ndims = n.two_ndims.max(0) as usize;
                if n.list_len < ndims {
                    return Ok(false);
                }
                let narms = n.list_len - ndims;
                if let Some(ans) = self.exec_uncond_list(
                    h,
                    n.list,
                    narms,
                    ndims,
                    target,
                    target_mask,
                    check_siblings,
                    depth,
                    |_, _| Ok(false),
                    |host, d| host.two_level_raises(plan, target_mask, d as i32),
                )? {
                    return Ok(ans);
                }
                if ndims > 0 || narms > 1 {
                    return Ok(self
                        .exec_uncond_list(
                            h,
                            n.list,
                            0,
                            narms,
                            target,
                            target_mask,
                            check_siblings,
                            depth,
                            |host, i| {
                                if i > 0 {
                                    host.two_level_raises(plan, target_mask, -2)
                                } else {
                                    Ok(false)
                                }
                            },
                            |_, _| Ok(false),
                        )?
                        .unwrap_or(false));
                }
                Ok(false)
            }
            _ => Ok(false),
        }
    }

    /// Evaluates `lookup_skip_unsafe` and `probed_join_skip_unsafe`.
    pub fn lookup_skip_unsafe<H: FusePlanHost>(
        &mut self,
        h: &mut H,
        plan: PlanId,
        probed: bool,
    ) -> Result<bool, SiftError> {
        let root = h.inspect_plan(plan, true, false)?;
        if (root.flags & FPF_EXT_PARAM_NONEMPTY) != 0 {
            return Ok(true);
        }
        if probed {
            let mut cur_id = plan;
            let mut cur = root;
            while cur_id.0 != 0 && cur.kind == FPK_SUBQUERY_SCAN {
                if (cur.flags & FPF_QUAL_OR_INIT_NONEMPTY) != 0
                    || (cur.flags & FPF_TLIST_QUIET) == 0
                {
                    return Ok(true);
                }
                cur_id = cur.subplan;
                if cur_id.0 == 0 {
                    break;
                }
                cur = h.inspect_plan(cur_id, true, false)?;
            }
            if cur_id.0 != 0 && cur.kind == FPK_NESTLOOP {
                return self.probed_join_skip_unsafe(h, cur);
            }
        }
        self.plan_may_raise(h, plan, 0)
    }

    fn probed_join_skip_unsafe<H: FusePlanHost>(
        &mut self,
        h: &mut H,
        nl: PlanNodeView,
    ) -> Result<bool, SiftError> {
        if (nl.flags & FPF_IS_JOIN_INNER) == 0
            || (nl.flags & FPF_QUAL_OR_INIT_NONEMPTY) != 0
            || (nl.flags & FPF_TLIST_QUIET) == 0
            || (nl.flags & FPF_NEST_PARAMS_BAD) != 0
            || (nl.flags & FPF_INNER_PARAMS_COVERED) == 0
            || nl.left.0 == 0
            || nl.right.0 == 0
        {
            return Ok(true);
        }
        let outer = h.inspect_plan(nl.left, true, false)?;
        if outer.kind != FPK_CUSTOM_SCAN
            || (outer.flags & FPF_HAS_AGG_SPEC) == 0
            || (outer.flags & FPF_HAS_CUSTOM_PRIV) == 0
            || (outer.flags & FPF_QUAL_OR_INIT_NONEMPTY) != 0
            || (outer.flags & FPF_EXT_PARAM_NONEMPTY) != 0
            || (outer.flags & FPF_TLIST_QUIET) == 0
            || (outer.flags & FPF_KEYS_BAD) != 0
        {
            return Ok(true);
        }
        if self.plan_list_may_raise(h, outer.list, outer.list_len, 0, 1)?
            || self.plan_may_raise(h, nl.right, 0)?
        {
            return Ok(true);
        }
        h.probe_spec_raises(nl.left)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct MockHost {
        nodes: BTreeMap<u64, PlanNodeView>,
        lists: BTreeMap<u64, Vec<PlanId>>,
    }

    impl FusePlanHost for MockHost {
        fn inspect_plan(
            &mut self,
            plan: PlanId,
            _reject_volatile: bool,
            _allow_cte_subplan: bool,
        ) -> Result<PlanNodeView, SiftError> {
            Ok(self.nodes.get(&plan.0).copied().unwrap_or_default())
        }
        fn inspect_init(&mut self, _list: PlanId, _idx: usize) -> Result<InitPlanView, SiftError> {
            Ok(InitPlanView::default())
        }
        fn list_plan(&mut self, list: PlanId, idx: usize) -> Result<PlanId, SiftError> {
            Ok(self.lists[&list.0][idx])
        }
        fn cte_subplan(&mut self, _cte_id: i32) -> Result<PlanId, SiftError> {
            Ok(PlanId(0))
        }
        fn custom_spec_raises(
            &mut self,
            _plan: PlanId,
            _target_mask: u8,
        ) -> Result<(bool, bool), SiftError> {
            Ok((false, false))
        }
        fn two_level_raises(
            &mut self,
            _plan: PlanId,
            _target_mask: u8,
            _dim_idx: i32,
        ) -> Result<bool, SiftError> {
            Ok(false)
        }
        fn agg_chain_sort_cols_bad(&mut self, _agg: PlanId, _ch: PlanId) -> Result<bool, SiftError> {
            Ok(false)
        }
        fn probe_spec_raises(&mut self, _keys_cs: PlanId) -> Result<bool, SiftError> {
            Ok(false)
        }
    }

    #[test]
    fn quiet_custom_scan_walks_child_plans_for_raise_check() {
        let mut host = MockHost {
            nodes: BTreeMap::new(),
            lists: BTreeMap::new(),
        };
        // Quiet child scan (id=2) under quiet custom scan (id=1, e.g. Sift Scope Union Semi-Probe)
        host.nodes.insert(
            2,
            PlanNodeView {
                kind: FPK_SCAN_BASIC,
                ..Default::default()
            },
        );
        host.lists.insert(10, vec![PlanId(2)]);
        host.nodes.insert(
            1,
            PlanNodeView {
                kind: FPK_CUSTOM_SCAN,
                flags: FPF_IS_QUIET_CUSTOM,
                list: PlanId(10),
                list_len: 1,
                ..Default::default()
            },
        );
        let mut w = FusePlanWalker::new(0, true, false);
        assert!(!w.plan_may_raise(&mut host, PlanId(1), 0).unwrap());

        // Raising child scan (id=3) under quiet custom scan (id=4) must still report may_raise=true.
        host.nodes.insert(
            3,
            PlanNodeView {
                kind: FPK_SCAN_BASIC,
                flags: FPF_SELF_UNSAFE,
                ..Default::default()
            },
        );
        host.lists.insert(11, vec![PlanId(3)]);
        host.nodes.insert(
            4,
            PlanNodeView {
                kind: FPK_CUSTOM_SCAN,
                flags: FPF_IS_QUIET_CUSTOM,
                list: PlanId(11),
                list_len: 1,
                ..Default::default()
            },
        );
        assert!(w.plan_may_raise(&mut host, PlanId(4), 0).unwrap());

        // Unknown custom scan without FPF_IS_QUIET_CUSTOM still conservatively reports may_raise=true.
        host.nodes.insert(
            5,
            PlanNodeView {
                kind: FPK_CUSTOM_SCAN,
                list: PlanId(10),
                list_len: 1,
                ..Default::default()
            },
        );
        assert!(w.plan_may_raise(&mut host, PlanId(5), 0).unwrap());
    }
}
