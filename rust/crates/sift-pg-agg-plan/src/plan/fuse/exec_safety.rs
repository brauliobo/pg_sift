use crate::plan::node::ca;
use crate::plan::node::snapshot;
use crate::plan::node::{
    FIRST_NORMAL_OBJECT_ID, pg_bms_add, pg_bms_free, pg_bms_subset, pg_list_len, pg_list_nth,
    pg_list_nth_int, rs_out,
};
use crate::plan::order::first_path::distinct_on_res;
use core::ffi::c_void;
use core::ptr;
use sift_abi::PgList;
use sift_host::SiftError;
use sift_ht::fuse_plan::{
    FuseIndexMetaRaisesArgs, FusePlanHost, FusePlanWalker, InitPlanView, PlanId, PlanNodeView,
    fuse_index_meta_raises, fuse_win_op_raises,
};
use sift_pg_base::guard;
use sift_pg_base::pg::ast::{list_iter_oid, list_iter_ptr};
use sift_pg_core::sys::crt::host_cb as native_ast;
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
}
fn node_bad(n: *const sift_abi::PgNode, mode: i32) -> Result<bool, SiftError> {
    if n.is_null() {
        return Ok(false);
    }
    let sub = match mode {
        0 => 0,
        1 => 1,
        _ => 3,
    };
    let (f0, f1, _, f5) = ca::session_flags(sub, n.cast_mut())?;
    Ok(match mode {
        0 => f0,
        1 => f1,
        _ => f5,
    })
}
fn plan_exprs_hit(
    p: *const sift_abi::PgNode,
    stmt: *const sift_abi::PgNode,
    m: i32,
) -> Result<bool, SiftError> {
    let p0 = snapshot::plan_tree(p.cast_mut(), stmt.cast_mut())?;
    let p1 = snapshot::plan_details(p.cast_mut())?;
    let kind = p1.kind; // Fuse plan kind code (1..18)
    match kind {
        1 => node_bad(p1.expressions, m), // Result
        2 => Ok(node_bad(p1.expressions, m)?
            || node_bad(p1.secondary, m)?
            || (m == 0 && node_bad(p1.keys, m)?)), // HashJoin
        3 => Ok(node_bad(p1.expressions, m)? || node_bad(p1.secondary, m)?), // MergeJoin
        4 => {
            if m == 0 {
                for i_item in unsafe { list_iter_ptr::<sift_abi::PgNode>(p1.secondary.cast()) } {
                    let (_, _, _, arg2, _, _, _) = ca::append_op(
                        false,
                        true,
                        false,
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        i_item,
                        0,
                    )?;
                    if node_bad(arg2, m)? {
                        return Ok(true);
                    }
                }
            }
            node_bad(p1.expressions, m)
        }
        5 => Ok(node_bad(p1.expressions, m)?
            || node_bad(p1.secondary, m)?
            || node_bad(p1.keys, m)?
            || node_bad(p1.ordering, m)?),
        7 => Ok(m == 0 && (node_bad(p1.expressions, m)? || node_bad(p1.secondary, m)?)), // Limit
        8 => {
            if p1.subtype == 1 {
                node_bad(p1.expressions, m) // Hash
            } else if m == 0 && p1.subtype == 2 {
                Ok(node_bad(p1.expressions, m)?
                    || node_bad(p1.secondary, m)?
                    || node_bad(p1.keys, m)?)
            } else if m == 0 && p1.subtype == 4 {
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
fn plan_session_dep(
    ps: *mut sift_abi::PgNode,
    visited: &mut Vec<usize>,
) -> Result<bool, SiftError> {
    let a = snapshot::plan_state(ps, false)?;
    let plan = a.plan;
    let stmt = a.statement;
    let p0 = snapshot::plan_tree(plan, ptr::null_mut())?;
    if node_bad(p0.targets, 0)?
        || node_bad(p0.quals, 0)?
        || node_bad(p0.init_plans, 0)?
        || plan_exprs_hit(plan, stmt, 0)?
    {
        return Ok(true);
    }
    let b = snapshot::scan_state(ps, ptr::null_mut())?;
    if b.kind == 11 {
        let prod = b.child_or_index;
        if !visited.contains(&(prod as usize)) {
            visited.push(prod as usize);
            if plan_session_dep(prod, visited)? {
                return Ok(true);
            }
        }
    }
    if !b.inputs.is_null() {
        for item in crate::plan::node::pg_list_ptrs(b.inputs.cast()) {
            if plan_session_dep(item, visited)? {
                return Ok(true);
            }
        }
    }
    let (list, _) = snapshot::walk_state(ps, 2)?;
    for item in crate::plan::node::pg_list_ptrs(list.cast()) {
        if plan_session_dep(item, visited)? {
            return Ok(true);
        }
    }
    Ok(false)
}
pub unsafe extern "C" fn sift_agg_fuse_session_dependent(arm: *mut c_void) -> bool {
    rs_out(|| {
        let a = snapshot::plan_state(arm.cast(), false)?;
        let (plan, stmt) = (a.plan, a.statement);
        let p0 = snapshot::plan_tree(plan, ptr::null_mut())?;
        if plan_exprs_hit(plan, stmt, 0)? || node_bad(p0.init_plans, 0)? {
            return Ok(true);
        }
        let mut visited = Vec::new();
        let (list, _) = snapshot::walk_state(arm.cast(), 2)?;
        for item in crate::plan::node::pg_list_ptrs(list.cast()) {
            if plan_session_dep(item, &mut visited)? {
                return Ok(true);
            }
        }
        Ok(false)
    })
}
fn win_op_raises(op: u32) -> Result<bool, SiftError> {
    let opcode = if op != 0 {
        ca::column_op(1, 0, op, 0, 0, 0)?.oid1
    } else {
        0
    };
    Ok(fuse_win_op_raises(op, opcode))
}
fn type_user_compared(typid: u32) -> Result<bool, SiftError> {
    crate::ile::call_raises_ops::type_user_compared_impl(typid)
}
fn cols_may_raise(
    child: *const sift_abi::PgNode,
    ncols: i32,
    col_idx: *const i16,
    ops: *const u32,
) -> Result<bool, SiftError> {
    unsafe {
        if ncols <= 0 {
            return Ok(false);
        }
        if child.is_null() || col_idx.is_null() || ops.is_null() {
            return Ok(true);
        }
        let cols = guard::opt_slice(col_idx, ncols as usize);
        for (&att, &op) in cols.iter().zip(guard::opt_slice(ops, cols.len())) {
            let (ok, typ) = ca::target_info(3, child.cast_mut(), i32::from(att))?;
            if !ok || win_op_raises(op)? || type_user_compared(typ)? {
                return Ok(true);
            }
        }
        Ok(false)
    }
}
fn plan_cols_bad(
    p: *const sift_abi::PgNode,
    left: *const sift_abi::PgNode,
) -> Result<bool, SiftError> {
    let p2 = snapshot::sort_keys(p.cast_mut(), false)?;
    if p2.count <= 0 {
        return Ok(false);
    }
    let p1 = snapshot::plan_details(p.cast_mut())?;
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
    let (valid, has_exprs, has_pred, is_sift_col, indnkeyatts, indnatts, ncls, relam) =
        ca::index_meta(indexid, cls.as_mut_ptr().cast(), cls.len() as i32, allow_sc)?;
    if !valid {
        return Ok(true);
    }
    let natts = indnatts.max(0) as usize;
    let mut att_bad = vec![false; natts];
    for i in 1..=natts {
        att_bad[i - 1] = ca::attribute_bad(indexid, i as i32)?;
    }
    Ok(fuse_index_meta_raises(FuseIndexMetaRaisesArgs {
        index_valid: true,
        is_sift_col,
        relam,
        has_exprs,
        has_pred,
        indnkeyatts,
        indnatts,
        indclasses: &cls[..(ncls.max(0) as usize)],
        att_bad: &att_bad,
    }))
}
fn scan_relation_unsafe(
    pl: *const sift_abi::PgNode,
    rv: bool,
    rel: u32,
) -> Result<bool, SiftError> {
    if !rv {
        return Ok(false);
    }
    let a = snapshot::subplan(pl.cast_mut(), ptr::null_mut(), rel)?;
    if a.requires_check {
        return Ok(true);
    }
    let apps = a.append_relations;
    for item in crate::plan::node::pg_list_ptrs(apps.cast()) {
        let (_, _, _, _, _, oid1, oid2) = ca::append_op(
            true,
            false,
            false,
            item,
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
            0,
        )?;
        if oid1 == rel && oid2 != 0 {
            return Ok(true);
        }
    }
    Ok(false)
}
fn two_dim_may_raise(dm: *const sift_abi::PgNode) -> Result<bool, SiftError> {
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
        for i_item in unsafe { list_iter_oid(op_list.cast()) } {
            if i_item >= FIRST_NORMAL_OBJECT_ID {
                return Ok(true);
            }
        }
    }
    Ok(false)
}
fn two_post_may_raise(
    priv_list: *const sift_abi::PgNode,
    dp: *const sift_abi::PgNode,
    mask: u8,
) -> Result<bool, SiftError> {
    let np = pg_list_len(priv_list.cast())?;
    if np > 0 {
        let (f0, _, _, _, _, _, _) = ca::append_op(
            false,
            false,
            false,
            pg_list_nth(priv_list.cast(), 0)?,
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
            u32::from(mask),
        )?;
        if f0 {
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
        for s in crate::plan::node::pg_list_ptrs(s4.cast()) {
            if (pg_list_nth_int(s.cast(), 1)? as u32) >= FIRST_NORMAL_OBJECT_ID {
                return Ok(true);
            }
        }
    }
    Ok(false)
}
struct RsFusePlanHost {
    estate: *mut sift_abi::PgExecutorState,
    planned: *const sift_abi::PgNode,
    fact: *const sift_abi::PgNode,
}
impl FusePlanHost for RsFusePlanHost {
    fn inspect_plan(
        &mut self,
        plan: PlanId,
        rv: bool,
        allow_cte: bool,
    ) -> Result<PlanNodeView, SiftError> {
        let p = crate::pg::u64_const::<sift_abi::PgNode>(plan.0);
        let m = if rv { 2 } else { 1 };
        let p0 = snapshot::plan_tree(p.cast_mut(), self.planned.cast_mut())?;
        let p1 = snapshot::plan_details(p.cast_mut())?;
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
        let kind = p1.kind as u8;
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
                for item in crate::plan::node::pg_list_ptrs(p1.secondary.cast()) {
                    let (paramno, var) = crate::plan::node::nlp_param(item)?;
                    if ca::session_flags(4, var)?.3 {
                        fl |= 1 << 19;
                    }
                    ps_bms = pg_bms_add(ps_bms, paramno)?.cast();
                }
                if !right.is_null() {
                    let rp = snapshot::plan_tree(right, ptr::null_mut())?;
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
                        for i_item in unsafe { list_iter_oid(p1.chain_or_operators.cast()) } {
                            if win_op_raises(i_item)? {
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
                let p2 = snapshot::sort_keys(p.cast_mut(), false)?;
                if p1.requires_check
                    || cols_may_raise(left, p2.count, p2.columns.cast(), p2.operators.cast())?
                {
                    fl |= 2;
                }
            }
            8 => {
                if p1.subtype == 2 {
                    let p2a = snapshot::sort_keys(p.cast_mut(), false)?;
                    let p2b = snapshot::sort_keys(p.cast_mut(), true)?;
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
                    if left.is_null()
                        && right.is_null()
                        && qual.is_null()
                        && init_plan.is_null()
                        && !node_bad(tlist, m)?
                    {
                        fl |= 1 << 21;
                    }
                } else if p1.subtype == 4 {
                    let mut bad = if rv {
                        node_bad(p1.expressions, 2)?
                    } else {
                        ca::session_flags(2, p1.expressions)?.2
                    };
                    let nkeys = p1.option;
                    if nkeys > 0
                        && (p1.secondary.is_null()
                            || (pg_list_len(p1.expressions.cast())? as i32) < nkeys)
                    {
                        bad = true;
                    }
                    let hops = p1.secondary.cast::<u32>();
                    for (i, e) in crate::plan::node::pg_list_ptrs(p1.expressions.cast())
                        .take(nkeys.max(0) as usize)
                        .enumerate()
                    {
                        if bad {
                            break;
                        }
                        let hop = unsafe { guard::opt_slice(hops, nkeys as usize)[i] };
                        let et = native_ast::expr_type(e as *const _)? as u32;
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
                    let p2 = snapshot::sort_keys(p.cast_mut(), false)?;
                    if p2.count > 0 {
                        let mut bad = list_len == 0;
                        for ch in crate::plan::node::pg_list_ptrs(list.cast()) {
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
                        let (_, _, f2, _, _, _, oid2) = ca::append_op(
                            false,
                            true,
                            false,
                            self.estate.cast(),
                            ptr::null_mut(),
                            p.cast_mut(),
                            ptr::null_mut(),
                            0,
                        )?;
                        if f2 {
                            fl |= 1 << 7;
                            arm_mask = oid2 as u8;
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
                    if (!allow_cte && p1.index0 == 0)
                        || (p1.scan_rel > 0 && scan_relation_unsafe(self.planned, rv, p1.scan_rel)?)
                        || node_bad(p1.expressions, m)?
                        || p1.volatile
                    {
                        fl |= 1 << 10;
                    }
                    if p1.volatile
                        || native_ast::volatile(p1.expressions as *const _)? != 0
                        || native_ast::volatile(p1.keys as *const _)? != 0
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
                    if p1.index0 != 0 {
                        fl |= 1 << 22;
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
            left: PlanId((left) as usize as u64),
            right: PlanId((right) as usize as u64),
            subplan: PlanId((subplan) as usize as u64),
            list: PlanId((list) as usize as u64),
            list_len,
            init_list: PlanId((init_plan) as usize as u64),
            init_len: pg_list_len(init_plan.cast())?,
        })
    }
    fn inspect_init(&mut self, list: PlanId, idx: usize) -> Result<InitPlanView, SiftError> {
        let sp = pg_list_nth(crate::pg::u64_const::<PgList>(list.0), idx)?;
        let a = snapshot::subplan(self.planned.cast_mut(), sp, 0)?;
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
            subplan: PlanId((sub) as usize as u64),
        })
    }
    fn list_plan(&mut self, list: PlanId, idx: usize) -> Result<PlanId, SiftError> {
        Ok(PlanId(
            (pg_list_nth(crate::pg::u64_const::<PgList>(list.0), idx)?) as usize as u64,
        ))
    }
    fn cte_subplan(&mut self, cte_id: i32) -> Result<PlanId, SiftError> {
        let a = snapshot::subplan(self.planned.cast_mut(), ptr::null_mut(), 0)?;
        let subplans = a.subplans;
        if !subplans.is_null() && cte_id >= 1 && (cte_id as usize) <= pg_list_len(subplans.cast())?
        {
            Ok(PlanId(
                (pg_list_nth(subplans.cast(), (cte_id - 1) as usize)?) as usize as u64,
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
        let p1 = snapshot::plan_details(crate::pg::node_ptr(plan.0))?;
        let (f0, f1, _, _, _, _, _) = ca::append_op(
            false,
            false,
            false,
            p1.secondary,
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
            u32::from(target_mask),
        )?;
        Ok((f0, f1))
    }
    fn two_level_raises(
        &mut self,
        plan: PlanId,
        target_mask: u8,
        dim_idx: i32,
    ) -> Result<bool, SiftError> {
        let p1 = snapshot::plan_details(crate::pg::node_ptr(plan.0))?;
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
        for item in crate::plan::node::pg_list_ptrs(dims.cast()) {
            bad |= two_dim_may_raise(item)?;
        }
        Ok(bad)
    }
    fn agg_chain_sort_cols_bad(&mut self, agg: PlanId, ch: PlanId) -> Result<bool, SiftError> {
        let p0 = snapshot::plan_tree(crate::pg::node_ptr(agg.0), ptr::null_mut())?;
        let p2 = snapshot::sort_keys(crate::pg::node_ptr(ch.0), false)?;
        cols_may_raise(p0.left, p2.count, p2.columns.cast(), p2.operators.cast())
    }
    fn probe_spec_raises(&mut self, keys_cs: PlanId) -> Result<bool, SiftError> {
        let p1 = snapshot::plan_details(crate::pg::node_ptr(keys_cs.0))?;
        let (f0, _, _, _, _, _, _) = ca::append_op(
            false,
            false,
            true,
            p1.secondary,
            self.fact.cast_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
            0,
        )?;
        Ok(f0)
    }
}
fn make_plan_walker(w_ptr: *const CPlanRaiseWalk) -> (RsFusePlanHost, FusePlanWalker) {
    let w = unsafe { &*w_ptr };
    (
        RsFusePlanHost {
            estate: w.estate,
            planned: w.planned.cast(),
            fact: ptr::null(),
        },
        FusePlanWalker::new(w.target_mask, w.reject_volatile, w.allow_cte_subplan),
    )
}
pub unsafe extern "C" fn sift_agg_fuse_plan_may_raise(
    w_ptr: *mut CPlanRaiseWalk,
    plan: *const c_void,
    target_raise_mask: u8,
) -> bool {
    rs_out(|| {
        let (mut host, mut walker) = make_plan_walker(w_ptr);
        walker.plan_may_raise(
            &mut host,
            PlanId((plan.cast_mut()) as usize as u64),
            target_raise_mask,
        )
    })
}
pub unsafe extern "C" fn agg_lookup_skip_unsafe(
    state: *const c_void,
    probed: bool,
    fact: *const c_void,
) -> bool {
    rs_out(|| {
        let a = snapshot::plan_state(state as *mut sift_abi::PgNode, false)?;
        let mut host = RsFusePlanHost {
            estate: ptr::null_mut(),
            planned: a.statement,
            fact: fact.cast(),
        };
        let mut walker = FusePlanWalker::new(0, true, false);
        walker.lookup_skip_unsafe(&mut host, PlanId((a.plan) as usize as u64), probed)
    })
}
pub unsafe extern "C" fn sift_agg_subplan_is_quiet(
    planned: *const c_void,
    plan: *const c_void,
) -> bool {
    rs_out(|| {
        if planned.is_null() || plan.is_null() {
            return Ok(false);
        }
        let p0 = snapshot::plan_tree(plan as *mut sift_abi::PgNode, ptr::null_mut())?;
        if p0.has_external_params {
            return Ok(false);
        }
        let mut host = RsFusePlanHost {
            estate: ptr::null_mut(),
            planned: planned.cast(),
            fact: ptr::null(),
        };
        let mut walker = FusePlanWalker::new(0, true, true);
        Ok(!walker.plan_may_raise(&mut host, PlanId((plan.cast_mut()) as usize as u64), 0)?)
    })
}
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
            PlanId((plan.cast_mut()) as usize as u64),
            PlanId((target.cast_mut()) as usize as u64),
            target_raise_mask,
            check_siblings,
        )
    })
}
