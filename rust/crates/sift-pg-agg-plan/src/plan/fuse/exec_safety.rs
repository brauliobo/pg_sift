//! Live C-ABI cutover for `src/agg/accumulator.h` (replaces `src/host_pg/agg_exec_fuse_safety.c`).

use crate::plan::node::ca::{self, Request};
use core::ffi::c_void;
use core::ptr;

use sift_host::SiftError;
use sift_ht::fuse_plan::{
    FusePlanHost, FusePlanWalker, InitPlanView, PlanId, PlanNodeView, fuse_index_meta_raises,
    fuse_win_op_raises,
};

use crate::hooks::pg_op;

use crate::plan::node::{
    FIRST_NORMAL_OBJECT_ID, pg_bms_add, pg_bms_free, pg_bms_subset, pg_list_len, pg_list_nth,
    pg_list_nth_int, pg_list_nth_oid, rs_out,
};
use crate::plan::order::first_path::distinct_on_res;

/// C-ABI mirror of `PlanRaiseWalk` (`src/agg/accumulator.h`).
#[repr(C)]
#[derive(Debug)]
pub struct CPlanRaiseWalk {
    pub estate: *mut sift_abi::PgExecutorState,
    pub planned: *const c_void,
    pub target_mask: u8,
    pub reject_volatile: bool,
    pub allow_cte_subplan: bool,
    pub visiting: *mut c_void,
    pub sub_memo: *mut u8,
}

/// C-ABI prefix of `SiftAggFuseArm` (`src/agg/accumulator.h`).
#[repr(C)]
struct FuseArmPrefix {
    owner: *mut c_void,
    // `raise_mask` is read via C? Wait: let's check exact offset of `raise_mask` or expose it!
    // We check `SiftAggFuseArm` exact layout before compiling!
}

fn node_bad(n: *const c_void, mode: i32) -> Result<bool, SiftError> {
    if n.is_null() {
        return Ok(false);
    }
    let sub = match mode {
        0 => 0,
        1 => 1,
        _ => 3,
    };
    let a = ca::Session {
        index0: sub,
        arg0: n.cast_mut(),
        ..Default::default()
    }
    .run()?;
    Ok(match mode {
        0 => a.flag0,
        1 => a.flag1,
        _ => a.flag5,
    })
}

fn plan_exprs_hit(p: *const c_void, stmt: *const c_void, m: i32) -> Result<bool, SiftError> {
    let p0 = crate::plan::node::snapshot::plan_tree(p.cast_mut(), stmt.cast_mut())?;
    let p1 = crate::plan::node::snapshot::plan_details(p.cast_mut())?;
    let kind = p1.kind; // Fuse plan kind code (1..18)
    match kind {
        1 => node_bad(p1.expressions, m), // Result
        2 => Ok(node_bad(p1.expressions, m)?
            || node_bad(p1.secondary, m)?
            || (m == 0 && node_bad(p1.keys, m)?)), // HashJoin
        3 => Ok(node_bad(p1.expressions, m)? || node_bad(p1.secondary, m)?), // MergeJoin
        4 => {
            // NestLoop
            if m == 0 {
                let np = pg_list_len(p1.secondary.cast())?;
                for i in 0..np {
                    let mut pa = ca::Append::default();
                    pa.oid0 = 5;
                    pa.flag1 = true;
                    pa.arg3 = pg_list_nth(p1.secondary.cast(), i)?;
                    pa.execute()?;
                    if node_bad(pa.arg2, m)? {
                        return Ok(true);
                    }
                }
            }
            node_bad(p1.expressions, m)
        }
        5 => {
            // Scans (IndexScan/IndexOnlyScan/BitmapIndexScan/BitmapHeapScan/TidScan/TidRangeScan/FunctionScan/ValuesScan)
            Ok(node_bad(p1.expressions, m)?
                || node_bad(p1.secondary, m)?
                || node_bad(p1.keys, m)?
                || node_bad(p1.ordering, m)?)
        }
        7 => Ok(m == 0 && (node_bad(p1.expressions, m)? || node_bad(p1.secondary, m)?)), // Limit
        8 => {
            // WindowAgg / Memoize / Hash / Sort / ...
            // Hash: hashkeys in p1.expressions always checked; WindowAgg/Memoize checked only for m == 0
            if p1.subtype == 1 {
                node_bad(p1.expressions, m) // Hash
            } else if m == 0 && p1.subtype == 2 {
                // WindowAgg: startOffset, endOffset, runCondition
                Ok(node_bad(p1.expressions, m)?
                    || node_bad(p1.secondary, m)?
                    || node_bad(p1.keys, m)?)
            } else if m == 0 && p1.subtype == 4 {
                // Memoize: param_exprs only (p1.secondary is Oid *hashOperators, not a Node)
                node_bad(p1.expressions, m)
            } else {
                Ok(false)
            }
        }
        13 | 14 => Ok(m == 0 && node_bad(p0.pruning_or_params, m)?), // Append / MergeAppend part_prune
        15 => Ok(m == 0 && (node_bad(p1.expressions, m)? || node_bad(p1.secondary, m)?)), // CustomScan
        18 => Ok(m == 0 && node_bad(p1.expressions, m)?), // TableFuncScan / SampleScan
        _ => Ok(false),
    }
}

fn plan_session_dep(ps: *mut c_void, visited: &mut Vec<usize>) -> Result<bool, SiftError> {
    let a = crate::plan::node::snapshot::plan_state(ps, false)?;
    let plan = a.plan;
    let stmt = a.statement;
    let p0 = crate::plan::node::snapshot::plan_tree(plan, ptr::null_mut())?;
    if node_bad(p0.targets, 0)?
        || node_bad(p0.quals, 0)?
        || node_bad(p0.init_plans, 0)?
        || plan_exprs_hit(plan, stmt, 0)?
    {
        return Ok(true);
    }
    let b = crate::plan::node::snapshot::scan_state(ps, core::ptr::null_mut())?;
    if b.kind == 11 {
        // CteScanState
        let prod = b.child_or_index;
        if !visited.contains(&(prod as usize)) {
            visited.push(prod as usize);
            if plan_session_dep(prod, visited)? {
                return Ok(true);
            }
        }
    }
    if !b.inputs.is_null() {
        // Two-level custom scan inputs
        for i in 0..pg_list_len(b.inputs.cast())? {
            if plan_session_dep(pg_list_nth(b.inputs.cast(), i)?, visited)? {
                return Ok(true);
            }
        }
    }
    let kids = crate::plan::node::snapshot::walk_state(ps, 2)?;
    let list = kids.states;
    for i in 0..pg_list_len(list.cast())? {
        if plan_session_dep(pg_list_nth(list.cast(), i)?, visited)? {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Checks whether a fused arm's PlanState depends on session state (`sift_agg_fuse_session_dependent`).
///
/// # Safety
/// `arm` must be a valid `PlanState` pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_fuse_session_dependent(arm: *mut c_void) -> bool {
    rs_out(|| {
        let a = crate::plan::node::snapshot::plan_state(arm, false)?;
        let plan = a.plan;
        let stmt = a.statement;
        let p0 = crate::plan::node::snapshot::plan_tree(plan, ptr::null_mut())?;
        if plan_exprs_hit(plan, stmt, 0)? || node_bad(p0.init_plans, 0)? {
            return Ok(true);
        }
        let mut visited = Vec::new();
        let kids = crate::plan::node::snapshot::walk_state(arm, 2)?;
        let list = kids.states;
        for i in 0..pg_list_len(list.cast())? {
            if plan_session_dep(pg_list_nth(list.cast(), i)?, &mut visited)? {
                return Ok(true);
            }
        }
        Ok(false)
    })
}

fn win_op_raises(op: u32) -> Result<bool, SiftError> {
    let opcode = if op != 0 {
        let mut a = ca::Column::default();
        a.oid0 = 1;
        a.oid2 = op;
        a.execute()?;
        a.oid1
    } else {
        0
    };
    Ok(fuse_win_op_raises(op, opcode))
}

fn type_user_compared(typid: u32) -> Result<bool, SiftError> {
    let mut a = ca::UserFunction::default();
    a.index0 = 2;
    a.oid1 = typid;
    a.execute()?;
    Ok(a.flag0)
}

fn cols_may_raise(
    child: *const c_void,
    ncols: i32,
    col_idx: *const i16,
    ops: *const u32,
) -> Result<bool, SiftError> {
    if ncols <= 0 {
        return Ok(false);
    }
    if child.is_null() || col_idx.is_null() || ops.is_null() {
        return Ok(true);
    }
    for (i, &att) in unsafe { sift_pg_base::guard::opt_slice(col_idx, ncols as usize) }
        .iter()
        .enumerate()
    {
        let op = unsafe { *ops.add(i) };
        let mut a = ca::Target::default();
        a.oid0 = 3;
        a.arg0 = child.cast_mut();
        a.index1 = i32::from(att);
        a.execute()?;
        if !a.flag0 || win_op_raises(op)? || type_user_compared(a.oid1)? {
            return Ok(true);
        }
    }
    Ok(false)
}

fn plan_cols_bad(p: *const c_void, left: *const c_void) -> Result<bool, SiftError> {
    let p2 = crate::plan::node::snapshot::sort_keys(p.cast_mut(), false)?;
    if p2.count <= 0 {
        return Ok(false);
    }
    // Skip Limit, MergeAppend, WindowAgg here (handled specifically in inspect_plan).
    let p1 = crate::plan::node::snapshot::plan_details(p.cast_mut())?;
    if matches!(p1.kind, 7 | 14) || (p1.kind == 8 && p1.subtype == 2) {
        return Ok(false);
    }
    cols_may_raise(
        left,
        p2.count,
        p2.columns.cast::<i16>(),
        p2.operators.cast::<u32>(),
    )
}

fn index_oid_may_raise(indexid: u32, allow_sc: bool) -> Result<bool, SiftError> {
    if indexid == 0 {
        return Ok(true);
    }
    let mut cls = [0u32; 64];
    let mut a = ca::Index::default();
    a.oid1 = indexid;
    a.arg0 = cls.as_mut_ptr().cast();
    a.index2 = cls.len() as i32;
    a.flag4 = allow_sc;
    a.execute()?;
    if !a.flag0 {
        return Ok(true);
    }
    let natts = a.index1.max(0) as usize;
    let mut att_bad = vec![false; natts];
    for i in 1..=natts {
        let mut aa = ca::Attribute::default();
        aa.oid1 = indexid;
        aa.index0 = i as i32;
        aa.execute()?;
        att_bad[i - 1] = aa.flag0;
    }
    Ok(fuse_index_meta_raises(
        true,
        a.flag3,
        a.oid2,
        a.flag1,
        a.flag2,
        a.index0,
        a.index1,
        &cls[..(a.index2.max(0) as usize)],
        &att_bad,
    ))
}

fn scan_relation_unsafe(pl: *const c_void, rv: bool, rel: u32) -> Result<bool, SiftError> {
    if !rv {
        return Ok(false);
    }
    let a = crate::plan::node::snapshot::subplan(pl.cast_mut(), core::ptr::null_mut(), rel)?;
    if a.requires_check {
        return Ok(true);
    }
    let apps = a.append_relations;
    for i in 0..pg_list_len(apps.cast())? {
        let aa = ca::Append {
            oid0: 5,
            arg0: pg_list_nth(apps.cast(), i)?,
            flag0: true,
            ..Default::default()
        }
        .run()?;
        if aa.oid1 == rel && aa.oid2 != 0 {
            return Ok(true);
        }
    }
    Ok(false)
}

fn two_dim_may_raise(dm: *const c_void) -> Result<bool, SiftError> {
    let n = pg_list_len(dm.cast())?;
    let ops = if n >= 4 {
        pg_list_nth(dm.cast(), 3)?
    } else {
        ptr::null_mut()
    };
    if (n >= 2 && node_bad(pg_list_nth(dm.cast(), 1)?, 1)?)
        || (n >= 3 && node_bad(pg_list_nth(dm.cast(), 2)?, 1)?)
        || (pg_list_len(ops.cast())? >= 4 && node_bad(pg_list_nth(ops.cast(), 3)?, 1)?)
    {
        return Ok(true);
    }
    if !ops.is_null() {
        let op_list = pg_list_nth(ops.cast(), 0)?;
        for i in 0..pg_list_len(op_list.cast())? {
            if pg_list_nth_oid(op_list.cast(), i)? >= FIRST_NORMAL_OBJECT_ID {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

fn two_post_may_raise(
    priv_list: *const c_void,
    dp: *const c_void,
    mask: u8,
) -> Result<bool, SiftError> {
    let np = pg_list_len(priv_list.cast())?;
    if np > 0 {
        let mut sa = ca::Append::default();
        sa.oid0 = 5;
        sa.arg0 = pg_list_nth(priv_list.cast(), 0)?;
        sa.oid1 = u32::from(mask);
        sa.execute()?;
        if sa.flag0 {
            return Ok(true);
        }
    }
    if (np >= 2 && node_bad(pg_list_nth(priv_list.cast(), 1)?, 1)?)
        || (pg_list_len(dp.cast())? >= 2 && node_bad(pg_list_nth(dp.cast(), 1)?, 1)?)
    {
        return Ok(true);
    }
    if np >= 4 {
        let s4 = pg_list_nth(priv_list.cast(), 3)?;
        for i in 0..pg_list_len(s4.cast())? {
            let s = pg_list_nth(s4.cast(), i)?;
            if (pg_list_nth_int(s.cast(), 1)? as u32) >= FIRST_NORMAL_OBJECT_ID {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

struct RsFusePlanHost {
    estate: *mut sift_abi::PgExecutorState,
    planned: *const c_void,
    fact: *const c_void,
}

impl FusePlanHost for RsFusePlanHost {
    fn inspect_plan(
        &mut self,
        plan: PlanId,
        rv: bool,
        allow_cte: bool,
    ) -> Result<PlanNodeView, SiftError> {
        let p = plan.0 as usize as *const c_void;
        let m = if rv { 2 } else { 1 };
        let p0 = crate::plan::node::snapshot::plan_tree(p.cast_mut(), self.planned.cast_mut())?;
        let p1 = crate::plan::node::snapshot::plan_details(p.cast_mut())?;
        let left = p0.left;
        let right = p0.right;
        let tlist = p0.targets;
        let qual = p0.quals;
        let init_plan = p0.init_plans;

        let mut fl: u32 = 0;
        if node_bad(tlist, m)? || node_bad(qual, m)? {
            fl |= 1;
        }
        if plan_exprs_hit(p, self.planned, m)? || plan_cols_bad(p, left)? {
            fl |= 2;
        }
        if p0.has_external_params {
            fl |= 1 << 12;
        }
        if !qual.is_null() || !init_plan.is_null() {
            fl |= 1 << 13;
        }
        if p0.quiet_targets {
            fl |= 1 << 14;
        }
        if node_bad(tlist, 1)? || node_bad(qual, 1)? {
            fl |= 1 << 16;
        }

        let kind = if !self.fact.is_null()
            && p1.kind == u32::from(sift_ht::fuse_plan::FPK_CUSTOM_SCAN)
            && p1.subtype == 5
            && p1.chain_or_operators.is_null()
            && !left.is_null()
            && !node_bad(p1.expressions, m)?
            && !node_bad(p1.keys, m)?
        {
            sift_ht::fuse_plan::FPK_SINGLE_CHILD
        } else {
            p1.kind as u8
        };
        let mut arm_mask = 0u8;
        let mut cte_id = 0i32;
        let mut two_ndims = 0i32;
        let mut subplan = ptr::null_mut();
        let mut list = ptr::null_mut();
        let mut list_len = 0usize;

        match kind {
            1 => {
                if !p1.expressions.is_null() {
                    fl |= 1 << 15;
                }
            }
            2 | 3 => {
                if p1.option == 2 {
                    // JOIN_FULL
                    fl |= 1 << 3;
                }
                if plan_exprs_hit(p, self.planned, 1)? {
                    fl |= 1 << 17;
                }
            }
            4 => {
                if p1.option == 0 && p1.expressions.is_null() {
                    fl |= 1 << 4;
                }
                let mut ps_bms = ptr::null_mut();
                for i in 0..pg_list_len(p1.secondary.cast())? {
                    let (paramno, var) =
                        crate::plan::node::nlp_param(pg_list_nth(p1.secondary.cast(), i)?)?;
                    if (ca::Session {
                        index0: 4,
                        arg0: var,
                        ..Default::default()
                    })
                    .run()?
                    .flag5
                    {
                        fl |= 1 << 19;
                    }
                    ps_bms = pg_bms_add(ps_bms, paramno)?.cast();
                }
                if !right.is_null() {
                    let rp = crate::plan::node::snapshot::plan_tree(right, ptr::null_mut())?;
                    if pg_bms_subset(rp.external_params, ps_bms)? {
                        fl |= 1 << 20;
                    }
                }
                pg_bms_free(ps_bms)?;
            }
            5 => {
                if p1.scan_rel > 0 && scan_relation_unsafe(self.planned, rv, p1.scan_rel)? {
                    fl |= 2;
                }
                if p1.index_id != 0 {
                    if index_oid_may_raise(p1.index_id, allow_cte)? {
                        fl |= 2;
                    }
                    if (fl & 2) == 0 && !p1.chain_or_operators.is_null() {
                        for i in 0..pg_list_len(p1.chain_or_operators.cast())? {
                            if win_op_raises(pg_list_nth_oid(p1.chain_or_operators.cast(), i)?)? {
                                fl |= 2;
                            }
                        }
                    }
                }
            }
            6 => {
                list = p1.chain_or_operators;
                list_len = pg_list_len(list.cast())?;
            }
            7 => {
                let p2 = crate::plan::node::snapshot::sort_keys(p.cast_mut(), false)?;
                if p1.requires_check
                    || cols_may_raise(left, p2.count, p2.columns.cast(), p2.operators.cast())?
                {
                    fl |= 2;
                }
            }
            8 => {
                if p1.subtype == 2 {
                    // WindowAgg
                    let p2a = crate::plan::node::snapshot::sort_keys(p.cast_mut(), false)?;
                    let p2b = ca::Ordering {
                        plan: p.cast_mut(),
                        ordering: true,
                        ..Default::default()
                    }
                    .run()?;
                    let rc_bad = if allow_cte {
                        p1.volatile
                    } else {
                        !p1.keys.is_null()
                    };
                    if p1.requires_check
                        || rc_bad
                        || cols_may_raise(
                            left,
                            p2a.count,
                            p2a.columns.cast(),
                            p2a.operators.cast(),
                        )?
                        || cols_may_raise(
                            left,
                            p2b.count,
                            p2b.columns.cast(),
                            p2b.operators.cast(),
                        )?
                    {
                        fl |= 2;
                    }
                } else if p1.subtype == 3 {
                    // Sort
                    if left.is_null()
                        && right.is_null()
                        && qual.is_null()
                        && init_plan.is_null()
                        && !node_bad(tlist, m)?
                    {
                        fl |= 1 << 21;
                    }
                } else if p1.subtype == 4 {
                    // Memoize
                    let mut bad = if rv {
                        node_bad(p1.expressions, 2)?
                    } else {
                        ca::Session {
                            index0: 2,
                            arg0: p1.expressions,
                            ..Default::default()
                        }
                        .run()?
                        .flag2
                    };
                    let nkeys = p1.option;
                    if nkeys > 0
                        && (p1.secondary.is_null()
                            || (pg_list_len(p1.expressions.cast())? as i32) < nkeys)
                    {
                        bad = true;
                    }
                    let hops = p1.secondary.cast::<u32>();
                    for i in 0..(nkeys.max(0) as usize) {
                        if bad {
                            break;
                        }
                        // SAFETY: `hops` covers `nkeys`.
                        let hop = unsafe { *hops.add(i) };
                        let e = pg_list_nth(p1.expressions.cast(), i)?;
                        let et = pg_op(6, e as usize as u64, 0, 0)? as u32;
                        if win_op_raises(hop)? || type_user_compared(et)? {
                            bad = true;
                        }
                    }
                    if bad {
                        fl |= 2;
                    }
                }
            }
            9 => {
                list = p1.chain_or_operators;
                list_len = pg_list_len(list.cast())?;
            }
            11 => {
                subplan = p1.chain_or_operators;
            }
            12 => {
                cte_id = p1.option;
            }
            13 | 14 => {
                list = p1.chain_or_operators;
                list_len = pg_list_len(list.cast())?;
                if p0.has_pruning {
                    fl |= 4;
                }
                if kind == 14 {
                    let p2 = crate::plan::node::snapshot::sort_keys(p.cast_mut(), false)?;
                    if p2.count > 0 {
                        let mut bad = list_len == 0;
                        for i in 0..list_len {
                            let ch = pg_list_nth(list.cast(), i)?;
                            bad |= cols_may_raise(
                                ch,
                                p2.count,
                                p2.columns.cast(),
                                p2.operators.cast(),
                            )?;
                        }
                        if bad {
                            fl |= 2;
                        }
                    }
                }
            }
            15 => {
                list = p1.chain_or_operators;
                list_len = pg_list_len(list.cast())?;
                if let Some(d) = distinct_on_res(p)? {
                    let (nkey, att, eqop, _) = d.keys();
                    fl |= 1 << 6;
                    if node_bad(p1.keys, m)?
                        || cols_may_raise(d.input, nkey, att, eqop)?
                        || cols_may_raise(
                            d.input,
                            d.first.nord,
                            d.first.ord_att.as_ptr(),
                            d.first.ord_sortop.as_ptr(),
                        )?
                        || cols_may_raise(
                            d.input,
                            d.first.nsort,
                            d.first.sort_att.as_ptr(),
                            d.first.sort_op.as_ptr(),
                        )?
                    {
                        fl |= 2;
                    }
                    subplan = d.input.cast_mut();
                } else {
                    if !self.estate.is_null() {
                        let mut fa = ca::Append::default();
                        fa.oid0 = 5;
                        fa.flag1 = true;
                        fa.arg0 = self.estate.cast();
                        fa.arg2 = p.cast_mut();
                        fa.execute()?;
                        if fa.flag2 {
                            fl |= 1 << 7;
                            arm_mask = fa.oid2 as u8;
                        }
                    }
                    if p1.requires_check {
                        fl |= 1 << 8;
                    }
                    if !p1.secondary.is_null() {
                        fl |= 1 << 9;
                    }
                    if node_bad(p1.keys, m)? {
                        fl |= 1 << 11;
                    }
                    if !allow_cte
                        || (p1.scan_rel > 0 && scan_relation_unsafe(self.planned, rv, p1.scan_rel)?)
                        || node_bad(p1.expressions, m)?
                        || p1.volatile
                    {
                        fl |= 1 << 10;
                    }
                    if p1.volatile
                        || pg_op(8, p1.expressions as usize as u64, 0, 0)? != 0
                        || pg_op(8, p1.keys as usize as u64, 0, 0)? != 0
                    {
                        fl |= 1 << 18;
                    }
                    if p1.two_level {
                        fl |= 1 << 5;
                        if pg_list_len(p1.secondary.cast())? >= 5 {
                            let dp = pg_list_nth(p1.secondary.cast(), 4)?;
                            if !dp.is_null() {
                                two_ndims = pg_list_len(pg_list_nth(dp.cast(), 0)?.cast())? as i32;
                            }
                        }
                    }
                }
            }
            _ => {}
        }
        let _ = FuseArmPrefix {
            owner: ptr::null_mut(),
        };
        Ok(PlanNodeView {
            kind: if kind == 18 { 0 } else { kind },
            arm_raise_mask: arm_mask,
            flags: fl,
            cte_id,
            two_ndims,
            left: PlanId(left as usize as u64),
            right: PlanId(right as usize as u64),
            subplan: PlanId(subplan as usize as u64),
            list: PlanId(list as usize as u64),
            list_len,
            init_list: PlanId(init_plan as usize as u64),
            init_len: pg_list_len(init_plan.cast())?,
        })
    }

    fn inspect_init(&mut self, list: PlanId, idx: usize) -> Result<InitPlanView, SiftError> {
        let sp = pg_list_nth(list.0 as usize as *const sift_abi::PgList, idx)?;
        let a = crate::plan::node::snapshot::subplan(self.planned.cast_mut(), sp, 0)?;
        let pid = a.id;
        let subplans = a.subplans;
        let sub =
            if !subplans.is_null() && pid >= 1 && (pid as usize) <= pg_list_len(subplans.cast())? {
                pg_list_nth(subplans.cast(), (pid - 1) as usize)?
            } else {
                ptr::null_mut()
            };
        Ok(InitPlanView {
            kind_ok: a.requires_check,
            use_hash_table: a.hashed,
            expr_raises: node_bad(a.args, 1)? || node_bad(a.test, 1)?,
            subplan: PlanId(sub as usize as u64),
        })
    }

    fn list_plan(&mut self, list: PlanId, idx: usize) -> Result<PlanId, SiftError> {
        Ok(PlanId(
            pg_list_nth(list.0 as usize as *const sift_abi::PgList, idx)? as usize as u64,
        ))
    }

    fn cte_subplan(&mut self, cte_id: i32) -> Result<PlanId, SiftError> {
        let a = crate::plan::node::snapshot::subplan(self.planned.cast_mut(), ptr::null_mut(), 0)?;
        let subplans = a.subplans;
        if !subplans.is_null() && cte_id >= 1 && (cte_id as usize) <= pg_list_len(subplans.cast())?
        {
            Ok(PlanId(
                pg_list_nth(subplans.cast(), (cte_id - 1) as usize)? as usize as u64,
            ))
        } else {
            Ok(PlanId(0))
        }
    }

    fn custom_spec_raises(
        &mut self,
        plan: PlanId,
        target_mask: u8,
    ) -> Result<(bool, bool), SiftError> {
        let p1 = crate::plan::node::snapshot::plan_details(plan.0 as usize as *mut c_void)?;
        let mut sa = ca::Append::default();
        sa.oid0 = 5;
        sa.arg0 = p1.secondary;
        sa.oid1 = u32::from(target_mask);
        sa.execute()?;
        Ok((sa.flag0, sa.flag1))
    }

    fn two_level_raises(
        &mut self,
        plan: PlanId,
        target_mask: u8,
        dim_idx: i32,
    ) -> Result<bool, SiftError> {
        let p1 = crate::plan::node::snapshot::plan_details(plan.0 as usize as *mut c_void)?;
        let priv_list = p1.secondary;
        let dp = if pg_list_len(priv_list.cast())? >= 5 {
            pg_list_nth(priv_list.cast(), 4)?
        } else {
            ptr::null_mut()
        };
        let dims = if !dp.is_null() {
            pg_list_nth(dp.cast(), 0)?
        } else {
            ptr::null_mut()
        };
        if dim_idx >= 0 {
            return two_dim_may_raise(pg_list_nth(dims.cast(), dim_idx as usize)?);
        }
        if dim_idx == -2 {
            return two_post_may_raise(priv_list, dp, target_mask);
        }
        let mut bad = two_post_may_raise(priv_list, dp, target_mask)?;
        for i in 0..pg_list_len(dims.cast())? {
            bad |= two_dim_may_raise(pg_list_nth(dims.cast(), i)?)?;
        }
        Ok(bad)
    }

    fn agg_chain_sort_cols_bad(&mut self, agg: PlanId, ch: PlanId) -> Result<bool, SiftError> {
        let p0 =
            crate::plan::node::snapshot::plan_tree(agg.0 as usize as *mut c_void, ptr::null_mut())?;
        let p2 = crate::plan::node::snapshot::sort_keys(ch.0 as usize as *mut c_void, false)?;
        cols_may_raise(p0.left, p2.count, p2.columns.cast(), p2.operators.cast())
    }

    fn probe_spec_raises(&mut self, keys_cs: PlanId) -> Result<bool, SiftError> {
        let p1 = crate::plan::node::snapshot::plan_details(keys_cs.0 as usize as *mut c_void)?;
        let mut sa = ca::Append::default();
        sa.oid0 = 5;
        sa.flag2 = true;
        sa.arg0 = p1.secondary;
        sa.arg1 = self.fact.cast_mut();
        sa.execute()?;
        Ok(sa.flag0)
    }
}

fn make_plan_walker(w_ptr: *const CPlanRaiseWalk) -> (RsFusePlanHost, FusePlanWalker) {
    // SAFETY: caller guarantees `w_ptr` is valid.
    let w = unsafe { &*w_ptr };
    (
        RsFusePlanHost {
            estate: w.estate,
            planned: w.planned,
            fact: ptr::null(),
        },
        FusePlanWalker::new(w.target_mask, w.reject_volatile, w.allow_cte_subplan),
    )
}

/// Checks whether `plan` may raise an error (`sift_agg_fuse_plan_may_raise`).
///
/// # Safety
/// `w` and `plan` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_fuse_plan_may_raise(
    w_ptr: *mut CPlanRaiseWalk,
    plan: *const c_void,
    target_raise_mask: u8,
) -> bool {
    rs_out(|| {
        let (mut host, mut walker) = make_plan_walker(w_ptr);
        walker.plan_may_raise(&mut host, PlanId(plan as usize as u64), target_raise_mask)
    })
}

/// Checks whether skipping a lookup join is unsafe (`agg_lookup_skip_unsafe`).
///
/// # Safety
/// `state` must be a valid `PlanState` pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn agg_lookup_skip_unsafe(
    state: *const c_void,
    probed: bool,
    fact: *const c_void,
) -> bool {
    rs_out(|| {
        let a = crate::plan::node::snapshot::plan_state(state.cast_mut(), false)?;
        let mut host = RsFusePlanHost {
            estate: ptr::null_mut(),
            planned: a.statement,
            fact,
        };
        let mut walker = FusePlanWalker::new(0, true, false);
        walker.lookup_skip_unsafe(&mut host, PlanId(a.plan as usize as u64), probed)
    })
}

/// Checks whether a subplan is guaranteed quiet (`sift_agg_subplan_is_quiet`).
pub unsafe extern "C" fn sift_agg_subplan_is_quiet(
    planned: *const c_void,
    plan: *const c_void,
) -> bool {
    rs_out(|| {
        if planned.is_null() || plan.is_null() {
            return Ok(false);
        }
        let p0 = crate::plan::node::snapshot::plan_tree(plan.cast_mut(), ptr::null_mut())?;
        if p0.has_external_params {
            return Ok(false);
        }
        let mut host = RsFusePlanHost {
            estate: ptr::null_mut(),
            planned,
            fact: ptr::null(),
        };
        let mut walker = FusePlanWalker::new(0, true, true);
        Ok(!walker.plan_may_raise(&mut host, PlanId(plan as usize as u64), 0)?)
    })
}

/// Checks whether `target` executes unconditionally inside `plan` (`sift_agg_fuse_plan_exec_unconditional`).
///
/// # Safety
/// `w`, `plan`, and `target` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_fuse_plan_exec_unconditional(
    w_ptr: *mut CPlanRaiseWalk,
    plan: *const c_void,
    target: *const c_void,
    target_raise_mask: u8,
    check_siblings: bool,
) -> bool {
    rs_out(|| {
        let (mut host, mut walker) = make_plan_walker(w_ptr);
        walker.plan_exec_unconditional(
            &mut host,
            PlanId(plan as usize as u64),
            PlanId(target as usize as u64),
            target_raise_mask,
            check_siblings,
        )
    })
}
