use crate::pg::NodeOpt;
use crate::plan::node::ca::{self, AppendOp};
use crate::plan::node::{FIRST_NORMAL_OBJECT_ID, pg_list_len, pg_list_nth, pg_list_nth_int, rs_out, snapshot};
use crate::plan::order::first_path::distinct_on_res;
use core::ffi::c_void;
use core::ptr;
use sift_abi::{PgList, PgNode};
use sift_host::SiftError;
use sift_ht::fuse_plan::{
    FuseIndexMetaRaisesArgs, FusePlanHost, FusePlanWalker, InitPlanView, PlanId, PlanNodeView, fuse_index_meta_raises,
    fuse_win_op_raises,
};
use sift_pg_base::guard;
use sift_pg_base::pg::borrow::{PgListRef, PgOidList, PgRef, PgRefOpt};
use sift_pg_core::sys::crt::host_cb as native_ast;
use sift_pg_sys::pg::{AppendRelInfo, NestLoopParam, Node, Plan, PlanState, PlannedStmt};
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
fn node_bad(n: Option<PgRef<'_, Node>>, mode: i32) -> Result<bool, SiftError> {
    if n.is_none() {
        return Ok(false);
    }
    let sub = match mode {
        0 => 0,
        1 => 1,
        _ => 3,
    };
    let (f0, f1, _, f5) = ca::session_flags(sub, n)?;
    Ok(match mode {
        0 => f0,
        1 => f1,
        _ => f5,
    })
}
fn plan_exprs_hit(p: PgRef<'_, Plan>, stmt: Option<PgRef<'_, PlannedStmt>>, m: i32) -> Result<bool, SiftError> {
    unsafe {
        let stmt_p = stmt.map_or(ptr::null_mut(), |s| s.as_ptr().cast());
        let p0 = snapshot::plan_tree(p.as_ptr().cast(), stmt_p)?;
        let p1 = snapshot::plan_details(p.as_ptr().cast())?;
        let n = |raw: *mut PgNode| PgRef::<Node>::from_raw(raw.cast());
        match p1.kind {
            1 => node_bad(n(p1.expressions), m),
            2 => Ok(node_bad(n(p1.expressions), m)?
                || node_bad(n(p1.secondary), m)?
                || (m == 0 && node_bad(n(p1.keys), m)?)),
            3 => Ok(node_bad(n(p1.expressions), m)? || node_bad(n(p1.secondary), m)?),
            4 => {
                if m == 0 {
                    for nlp in PgListRef::<Node>::from_raw(p1.secondary.cast()).of::<NestLoopParam>() {
                        if node_bad(nlp.paramval().map(PgRef::node), m)? {
                            return Ok(true);
                        }
                    }
                }
                node_bad(n(p1.expressions), m)
            }
            5 => Ok(node_bad(n(p1.expressions), m)?
                || node_bad(n(p1.secondary), m)?
                || node_bad(n(p1.keys), m)?
                || node_bad(n(p1.ordering), m)?),
            7 => Ok(m == 0 && (node_bad(n(p1.expressions), m)? || node_bad(n(p1.secondary), m)?)),
            8 => {
                if p1.subtype == 1 {
                    node_bad(n(p1.expressions), m)
                } else if m == 0 && p1.subtype == 2 {
                    Ok(node_bad(n(p1.expressions), m)? || node_bad(n(p1.secondary), m)? || node_bad(n(p1.keys), m)?)
                } else if m == 0 && p1.subtype == 4 {
                    node_bad(n(p1.expressions), m)
                } else {
                    Ok(false)
                }
            }
            13 | 14 => Ok(m == 0 && node_bad(n(p0.pruning_or_params), m)?),
            15 => Ok(m == 0 && (node_bad(n(p1.expressions), m)? || node_bad(n(p1.secondary), m)?)),
            18 => Ok(m == 0 && node_bad(n(p1.expressions), m)?),
            _ => Ok(false),
        }
    }
}
fn plan_session_dep(ps: PgRef<'_, PlanState>, visited: &mut Vec<usize>) -> Result<bool, SiftError> {
    unsafe {
        let a = snapshot::plan_state(ps.as_ptr().cast(), false)?;
        let Some(plan) = PgRef::<Plan>::from_raw(a.plan.cast()) else {
            return Ok(false);
        };
        let stmt = PgRef::<PlannedStmt>::from_raw(a.statement.cast());
        let p0 = snapshot::plan_tree(a.plan, ptr::null_mut())?;
        if node_bad(PgRef::from_raw(p0.targets.cast()), 0)?
            || node_bad(PgRef::from_raw(p0.quals.cast()), 0)?
            || node_bad(PgRef::from_raw(p0.init_plans.cast()), 0)?
            || plan_exprs_hit(plan, stmt, 0)?
        {
            return Ok(true);
        }
        let b = snapshot::scan_state(ps.as_ptr().cast(), ptr::null_mut())?;
        if b.kind == 11
            && let Some(prod) = PgRef::<PlanState>::from_raw(b.child_or_index.cast())
        {
            let key = prod.as_ptr() as usize;
            if !visited.contains(&key) {
                visited.push(key);
                if plan_session_dep(prod, visited)? {
                    return Ok(true);
                }
            }
        }
        for item in PgListRef::<PlanState>::from_raw(b.inputs.cast()).iter().flatten() {
            if plan_session_dep(item, visited)? {
                return Ok(true);
            }
        }
        let (list, _) = ca::walk(ps, 2)?;
        for item in PgListRef::<PlanState>::from_raw(list.cast()).iter().flatten() {
            if plan_session_dep(item, visited)? {
                return Ok(true);
            }
        }
        Ok(false)
    }
}
pub unsafe extern "C" fn sift_agg_fuse_session_dependent(arm: *mut sift_pg_sys::pg::PlanState) -> bool {
    rs_out(|| unsafe {
        let Some(arm_ps) = PgRef::<PlanState>::from_raw(arm.cast()) else {
            return Ok(false);
        };
        let a = snapshot::plan_state(arm.cast(), false)?;
        let Some(plan) = PgRef::<Plan>::from_raw(a.plan.cast()) else {
            return Ok(false);
        };
        let p0 = snapshot::plan_tree(a.plan, ptr::null_mut())?;
        if plan_exprs_hit(plan, PgRef::from_raw(a.statement.cast()), 0)?
            || node_bad(PgRef::from_raw(p0.init_plans.cast()), 0)?
        {
            return Ok(true);
        }
        let mut visited = Vec::new();
        let (list, _) = ca::walk(arm_ps, 2)?;
        for item in PgListRef::<PlanState>::from_raw(list.cast()).iter().flatten() {
            if plan_session_dep(item, &mut visited)? {
                return Ok(true);
            }
        }
        Ok(false)
    })
}
fn win_op_raises(op: u32) -> Result<bool, SiftError> {
    let opcode = if op != 0 { ca::column_op(1, 0, op, 0, 0, 0)?.oid1 } else { 0 };
    Ok(fuse_win_op_raises(op, opcode))
}
fn type_user_compared(typid: u32) -> Result<bool, SiftError> {
    crate::ile::safety::type_user_compared_impl(typid)
}
fn cols_may_raise(child: NodeOpt<'_>, n: i32, cols: &[i16], ops: &[u32]) -> Result<bool, SiftError> {
    if n <= 0 {
        return Ok(false);
    }
    let Some(plan) = (unsafe { PgRef::<Plan>::from_raw(child.as_ptr().cast()) }) else { return Ok(true) };
    let (Some(cols), Some(ops)) = (cols.get(..n as usize), ops.get(..n as usize)) else { return Ok(true) };
    for (&att, &op) in cols.iter().zip(ops) {
        let (ok, typ) = ca::target_info(plan, i32::from(att))?;
        if !ok || win_op_raises(op)? || type_user_compared(typ)? {
            return Ok(true);
        }
    }
    Ok(false)
}
fn ordering_may_raise(child: NodeOpt<'_>, order: &ca::Ordering) -> Result<bool, SiftError> {
    let n = order.count.max(0) as usize;
    // PostgreSQL supplies one column and operator per sort key.
    unsafe {
        cols_may_raise(
            child,
            order.count,
            guard::opt_slice(order.columns.cast(), n),
            guard::opt_slice(order.operators.cast(), n),
        )
    }
}
fn plan_cols_bad(p: NodeOpt<'_>, left: NodeOpt<'_>) -> Result<bool, SiftError> {
    let p2 = snapshot::sort_keys(p, false)?;
    if p2.count <= 0 {
        return Ok(false);
    }
    let p1 = snapshot::plan_details(p.as_ptr())?;
    if matches!(p1.kind, 7 | 14) || (p1.kind == 8 && p1.subtype == 2) {
        return Ok(false);
    }
    ordering_may_raise(left, &p2)
}
fn index_oid_may_raise(indexid: u32, allow_sc: bool) -> Result<bool, SiftError> {
    if indexid == 0 {
        return Ok(true);
    }
    let mut cls = [0u32; 64];
    let (valid, has_exprs, has_pred, is_sift_col, indnkeyatts, indnatts, ncls, relam) =
        ca::index_meta(indexid, &mut cls, allow_sc)?;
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
fn scan_relation_unsafe(pl: NodeOpt<'_>, rv: bool, rel: u32) -> Result<bool, SiftError> {
    if !rv {
        return Ok(false);
    }
    let a = snapshot::subplan(pl.as_ptr(), ptr::null_mut(), rel)?;
    if a.requires_check {
        return Ok(true);
    }
    let apps = unsafe { PgListRef::<Node>::from_raw(a.append_relations.cast()) };
    for item in apps.of::<AppendRelInfo>() {
        if item.child_relid() == rel && item.parent_reloid() != 0 {
            return Ok(true);
        }
    }
    Ok(false)
}
fn two_dim_may_raise(dm: PgListRef<'_, Node>) -> Result<bool, SiftError> {
    let ops = dm.get(3).and_then(PgRef::list).unwrap_or(PgListRef::NIL);
    if node_bad(dm.get(1), 1)? || node_bad(dm.get(2), 1)? || node_bad(ops.get(3), 1)? {
        return Ok(true);
    }
    if let Some(op_list) = ops.get(0).and_then(|n| n.cells::<u32>()) {
        for oid in op_list {
            if oid >= FIRST_NORMAL_OBJECT_ID {
                return Ok(true);
            }
        }
    }
    Ok(false)
}
fn two_post_may_raise(priv_list: PgListRef<'_, Node>, dp: PgListRef<'_, Node>, mask: u8) -> Result<bool, SiftError> {
    if let Some(item0) = priv_list.get(0).and_then(PgRef::list) {
        if ca::append_op(AppendOp::SpecMayRaise(item0, u32::from(mask)))?.0 {
            return Ok(true);
        }
    }
    if node_bad(priv_list.get(1), 1)? || node_bad(dp.get(1), 1)? {
        return Ok(true);
    }
    if let Some(s4) = priv_list.get(3).and_then(PgRef::list) {
        for s in s4.iter().flatten() {
            if (pg_list_nth_int(crate::pg::planner_ints(&s.as_ptr().cast()), 1)? as u32) >= FIRST_NORMAL_OBJECT_ID {
                return Ok(true);
            }
        }
    }
    Ok(false)
}
struct RsFusePlanHost {
    estate: *mut sift_abi::PgExecutorState,
    planned: *const PgNode,
    fact: *const PgNode,
}
impl FusePlanHost for RsFusePlanHost {
    fn inspect_plan(&mut self, plan: PlanId, rv: bool, allow_cte: bool) -> Result<PlanNodeView, SiftError> {
        unsafe {
            let p = crate::pg::u64_const::<PgNode>(plan.0);
            let m = if rv { 2 } else { 1 };
            let p0 = snapshot::plan_tree(p.cast_mut(), self.planned.cast_mut())?;
            let p1 = snapshot::plan_details(p.cast_mut())?;
            let (left, right, tlist, qual, init_plan) = (p0.left, p0.right, p0.targets, p0.quals, p0.init_plans);
            let n = |raw: *mut PgNode| PgRef::<Node>::from_raw(raw.cast());
            let mut fl: u32 = 0;
            if node_bad(n(tlist), m)? || node_bad(n(qual), m)? {
                fl |= 1;
            }
            let plan_r = PgRef::<Plan>::from_raw(p.cast());
            let stmt_r = PgRef::<PlannedStmt>::from_raw(self.planned.cast());
            if plan_r.map_or(Ok(false), |pr| plan_exprs_hit(pr, stmt_r, m))?
                || plan_cols_bad(PgRef::from_raw(p), PgRef::from_raw(left))?
            {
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
            if node_bad(n(tlist), 1)? || node_bad(n(qual), 1)? {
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
                    if plan_r.map_or(Ok(false), |pr| plan_exprs_hit(pr, stmt_r, 1))? {
                        fl |= 1 << 17;
                    }
                }
                4 => {
                    if p1.option == 0 && p1.expressions.is_null() {
                        fl |= 1 << 4;
                    }
                    let mut ps_bms = std::collections::BTreeSet::new();
                    for item in PgListRef::<Node>::from_raw(p1.secondary.cast()).of::<NestLoopParam>() {
                        if ca::session_flags(4, item.paramval().map(PgRef::node))?.3 {
                            fl |= 1 << 19;
                        }
                        ps_bms.insert(item.paramno() as u32);
                    }
                    if !right.is_null() {
                        let rp = snapshot::plan_tree(right, ptr::null_mut())?;
                        if sift_pg_base::pg::borrow::PgSet::from_raw(rp.external_params.cast())
                            .iter()
                            .all(|id| ps_bms.contains(&id))
                        {
                            fl |= 1 << 20;
                        }
                    }
                }
                5 => {
                    if p1.scan_rel > 0 && scan_relation_unsafe(PgRef::from_raw(self.planned), rv, p1.scan_rel)? {
                        fl |= 2;
                    }
                    if p1.index_id != 0 {
                        if index_oid_may_raise(p1.index_id, allow_cte)? {
                            fl |= 2;
                        }
                        if (fl & 2) == 0 && !p1.chain_or_operators.is_null() {
                            for i_item in PgOidList::from_raw(p1.chain_or_operators.cast()) {
                                if win_op_raises(i_item)? {
                                    fl |= 2;
                                }
                            }
                        }
                    }
                }
                6 => {
                    list = p1.chain_or_operators;
                    list_len = pg_list_len(crate::pg::planner_node(&list.cast()))?;
                }
                7 => {
                    let p2 = snapshot::sort_keys(PgRef::from_raw(p.cast_mut()), false)?;
                    if p1.requires_check || ordering_may_raise(PgRef::from_raw(left), &p2)? {
                        fl |= 2;
                    }
                }
                8 => {
                    if p1.subtype == 2 {
                        let p2a = snapshot::sort_keys(PgRef::from_raw(p.cast_mut()), false)?;
                        let p2b = snapshot::sort_keys(PgRef::from_raw(p.cast_mut()), true)?;
                        let rc_bad = if allow_cte { p1.volatile } else { !p1.keys.is_null() };
                        if p1.requires_check
                            || rc_bad
                            || ordering_may_raise(PgRef::from_raw(left), &p2a)?
                            || ordering_may_raise(PgRef::from_raw(left), &p2b)?
                        {
                            fl |= 2;
                        }
                    } else if p1.subtype == 3 {
                        if left.is_null()
                            && right.is_null()
                            && qual.is_null()
                            && init_plan.is_null()
                            && !node_bad(n(tlist), m)?
                        {
                            fl |= 1 << 21;
                        }
                    } else if p1.subtype == 4 {
                        let mut bad = if rv {
                            node_bad(n(p1.expressions), 2)?
                        } else {
                            ca::session_flags(2, n(p1.expressions))?.2
                        };
                        let nkeys = p1.option;
                        if nkeys > 0
                            && (p1.secondary.is_null()
                                || (pg_list_len(crate::pg::planner_node(&p1.expressions.cast()))? as i32) < nkeys)
                        {
                            bad = true;
                        }
                        let hops = p1.secondary.cast::<u32>();
                        for (i, e) in crate::pg::planner_list(&p1.expressions.cast())
                            .iter()
                            .map(|node| node.as_ptr().cast::<sift_abi::PgNode>())
                            .take(nkeys.max(0) as usize)
                            .enumerate()
                        {
                            if bad {
                                break;
                            }
                            let hop = guard::opt_slice(hops, nkeys as usize)[i];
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
                    list_len = pg_list_len(crate::pg::planner_node(&list.cast()))?;
                }
                11 => {
                    subplan = p1.chain_or_operators;
                }
                12 => {
                    cte_id = p1.option;
                }
                13 | 14 => {
                    list = p1.chain_or_operators;
                    list_len = pg_list_len(crate::pg::planner_node(&list.cast()))?;
                    if p0.has_pruning {
                        fl |= 4;
                    }
                    if kind == 14 {
                        let p2 = snapshot::sort_keys(PgRef::from_raw(p.cast_mut()), false)?;
                        if p2.count > 0 {
                            let mut bad = list_len == 0;
                            for ch in crate::pg::planner_list(&list.cast())
                                .iter()
                                .map(|node| node.as_ptr().cast::<sift_abi::PgNode>())
                            {
                                bad |= ordering_may_raise(PgRef::from_raw(ch), &p2)?;
                            }
                            if bad {
                                fl |= 2;
                            }
                        }
                    }
                }
                15 => {
                    list = p1.chain_or_operators;
                    list_len = pg_list_len(crate::pg::planner_node(&list.cast()))?;
                    if let Some(d) = distinct_on_res(PgRef::from_raw(p))? {
                        let (att, eqop, _) = d.keys();
                        fl |= 1 << 6;
                        if node_bad(n(p1.keys), m)?
                            || cols_may_raise(PgRef::from_raw(d.input), att.len() as i32, att, eqop)?
                            || cols_may_raise(
                                PgRef::from_raw(d.input),
                                d.first.nord,
                                &d.first.ord_att,
                                &d.first.ord_sortop,
                            )?
                            || cols_may_raise(
                                PgRef::from_raw(d.input),
                                d.first.nsort,
                                &d.first.sort_att,
                                &d.first.sort_op,
                            )?
                        {
                            fl |= 2;
                        }
                        subplan = d.input.cast_mut();
                    } else {
                        if let (Some(estate), Some(pr)) = (self.estate.as_ref(), plan_r) {
                            let (_, _, f2, oid2) = ca::append_op(AppendOp::FuseArm(estate, pr))?;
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
                        if node_bad(n(p1.keys), m)? {
                            fl |= 1 << 11;
                        }
                        if (!allow_cte && p1.index0 == 0)
                            || (p1.scan_rel > 0
                                && scan_relation_unsafe(PgRef::from_raw(self.planned), rv, p1.scan_rel)?)
                            || node_bad(n(p1.expressions), m)?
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
                            if pg_list_len(crate::pg::planner_node(&p1.secondary.cast()))? >= 5 {
                                let dp = pg_list_nth(crate::pg::planner_list(&p1.secondary.cast()), 4)?
                                    .as_ptr()
                                    .cast::<sift_abi::PgNode>();
                                if !dp.is_null() {
                                    two_ndims =
                                        pg_list_len(pg_list_nth(crate::pg::planner_list(&dp.cast()), 0)?)? as i32;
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
            let _ = FuseArmPrefix { owner: ptr::null_mut() };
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
                init_len: pg_list_len(crate::pg::planner_node(&init_plan.cast()))?,
            })
        }
    }
    fn inspect_init(&mut self, list: PlanId, idx: usize) -> Result<InitPlanView, SiftError> {
        let sp = pg_list_nth(crate::pg::planner_list(&crate::pg::u64_const::<PgList>(list.0).cast_mut().cast()), idx)?
            .as_ptr()
            .cast::<sift_abi::PgNode>();
        let a = snapshot::subplan(self.planned.cast_mut(), sp, 0)?;
        let pid = a.id;
        let subplans = a.subplans;
        let sub = if !subplans.is_null()
            && pid >= 1
            && (pid as usize) <= pg_list_len(crate::pg::planner_node(&subplans.cast()))?
        {
            pg_list_nth(crate::pg::planner_list(&subplans.cast()), (pid - 1) as usize)?
                .as_ptr()
                .cast::<sift_abi::PgNode>()
        } else {
            core::ptr::null_mut()
        };
        let (args_r, test_r) = unsafe { (PgRef::from_raw(a.args.cast()), PgRef::from_raw(a.test.cast())) };
        Ok(InitPlanView {
            kind_ok: a.requires_check,
            use_hash_table: a.hashed,
            expr_raises: node_bad(args_r, 1)? || node_bad(test_r, 1)?,
            subplan: PlanId((sub) as usize as u64),
        })
    }
    fn list_plan(&mut self, list: PlanId, idx: usize) -> Result<PlanId, SiftError> {
        Ok(PlanId(
            (pg_list_nth(crate::pg::planner_list(&crate::pg::u64_const::<PgList>(list.0).cast_mut().cast()), idx)?
                .as_ptr()
                .cast::<sift_abi::PgNode>()) as usize as u64,
        ))
    }
    fn cte_subplan(&mut self, cte_id: i32) -> Result<PlanId, SiftError> {
        let a = snapshot::subplan(self.planned.cast_mut(), ptr::null_mut(), 0)?;
        let subplans = a.subplans;
        if !subplans.is_null()
            && cte_id >= 1
            && (cte_id as usize) <= pg_list_len(crate::pg::planner_node(&subplans.cast()))?
        {
            Ok(PlanId(
                (pg_list_nth(crate::pg::planner_list(&subplans.cast()), (cte_id - 1) as usize)?
                    .as_ptr()
                    .cast::<sift_abi::PgNode>()) as usize as u64,
            ))
        } else {
            Ok(PlanId(0))
        }
    }
    fn custom_spec_raises(&mut self, plan: PlanId, target_mask: u8) -> Result<(bool, bool), SiftError> {
        let p1 = snapshot::plan_details(crate::pg::node_ptr(plan.0))?;
        let priv_list = unsafe { PgListRef::from_raw(p1.secondary.cast()) };
        let (f0, f1, _, _) = ca::append_op(AppendOp::SpecMayRaise(priv_list, u32::from(target_mask)))?;
        Ok((f0, f1))
    }
    fn two_level_raises(&mut self, plan: PlanId, target_mask: u8, dim_idx: i32) -> Result<bool, SiftError> {
        let p1 = snapshot::plan_details(crate::pg::node_ptr(plan.0))?;
        let priv_list = unsafe { PgListRef::<Node>::from_raw(p1.secondary.cast()) };
        let dp = priv_list.get(4).and_then(PgRef::list).unwrap_or(PgListRef::NIL);
        let dims = dp.get(0).and_then(PgRef::list).unwrap_or(PgListRef::NIL);
        if dim_idx >= 0 {
            let dm = dims.get(dim_idx as usize).and_then(PgRef::list).unwrap_or(PgListRef::NIL);
            return two_dim_may_raise(dm);
        }
        if dim_idx == -2 {
            return two_post_may_raise(priv_list, dp, target_mask);
        }
        let mut bad = two_post_may_raise(priv_list, dp, target_mask)?;
        for item in dims.iter().flatten() {
            if let Some(dm) = item.list() {
                bad |= two_dim_may_raise(dm)?;
            }
        }
        Ok(bad)
    }
    fn agg_chain_sort_cols_bad(&mut self, agg: PlanId, ch: PlanId) -> Result<bool, SiftError> {
        let p0 = snapshot::plan_tree(crate::pg::node_ptr(agg.0), ptr::null_mut())?;
        let p2 = snapshot::sort_keys(unsafe { PgRef::from_raw(crate::pg::node_ptr(ch.0)) }, false)?;
        ordering_may_raise(unsafe { PgRef::from_raw(p0.left) }, &p2)
    }
    fn probe_spec_raises(&mut self, keys_cs: PlanId) -> Result<bool, SiftError> {
        let p1 = snapshot::plan_details(crate::pg::node_ptr(keys_cs.0))?;
        let (priv_list, fact) = unsafe {
            (PgListRef::from_raw(p1.secondary.cast()), self.fact.cast::<sift_abi::handles::SiftAggScanSrc>().as_ref())
        };
        let Some(fact) = fact else {
            return Ok(false);
        };
        Ok(ca::append_op(AppendOp::ProbeSpecMayRaise(priv_list, fact))?.0)
    }
}
fn make_plan_walker(w: &CPlanRaiseWalk) -> (RsFusePlanHost, FusePlanWalker) {
    (
        RsFusePlanHost { estate: w.estate, planned: w.planned.cast(), fact: ptr::null() },
        FusePlanWalker::new(w.target_mask, w.reject_volatile, w.allow_cte_subplan),
    )
}
pub unsafe extern "C" fn sift_agg_fuse_plan_may_raise(
    w_ptr: *mut CPlanRaiseWalk,
    plan: *const sift_pg_sys::pg::Plan,
    target_raise_mask: u8,
) -> bool {
    rs_out(|| {
        let (mut host, mut walker) = make_plan_walker(unsafe { &*w_ptr });
        walker.plan_may_raise(&mut host, PlanId((plan.cast_mut()) as usize as u64), target_raise_mask)
    })
}
pub fn lookup_skip_unsafe(state: NodeOpt<'_>, probed: bool, fact: NodeOpt<'_>) -> Result<bool, sift_host::SiftError> {
    let a = snapshot::plan_state(state.as_ptr(), false)?;
    let mut host = RsFusePlanHost { estate: ptr::null_mut(), planned: a.statement, fact: fact.as_ptr().cast() };
    let mut walker = FusePlanWalker::new(0, true, false);
    walker.lookup_skip_unsafe(&mut host, PlanId((a.plan) as usize as u64), probed)
}
pub unsafe extern "C" fn agg_lookup_skip_unsafe(
    state: *const sift_pg_sys::pg::PlanState,
    probed: bool,
    fact: *const sift_abi::PgNode,
) -> bool {
    rs_out(|| unsafe { lookup_skip_unsafe(PgRef::from_raw(state.cast()), probed, PgRef::from_raw(fact.cast())) })
}
pub(crate) fn subplan_is_quiet(planned: NodeOpt<'_>, plan: NodeOpt<'_>) -> Result<bool, SiftError> {
    let (Some(planned), Some(plan)) = (planned, plan) else {
        return Ok(false);
    };
    let p0 = snapshot::plan_tree(plan.as_ptr(), ptr::null_mut())?;
    if p0.has_external_params {
        return Ok(false);
    }
    let mut host = RsFusePlanHost { estate: ptr::null_mut(), planned: planned.as_ptr().cast(), fact: ptr::null() };
    let mut walker = FusePlanWalker::new(0, true, true);
    Ok(!walker.plan_may_raise(&mut host, PlanId(plan.as_ptr() as usize as u64), 0)?)
}
pub unsafe extern "C" fn sift_agg_fuse_plan_exec_unconditional(
    w_ptr: *mut CPlanRaiseWalk,
    plan: *const sift_pg_sys::pg::Plan,
    target: *const sift_pg_sys::pg::Plan,
    target_raise_mask: u8,
    check_siblings: bool,
) -> bool {
    rs_out(|| {
        let (mut host, mut walker) = make_plan_walker(unsafe { &*w_ptr });
        walker.plan_exec_unconditional(
            &mut host,
            PlanId((plan.cast_mut()) as usize as u64),
            PlanId((target.cast_mut()) as usize as u64),
            target_raise_mask,
            check_siblings,
        )
    })
}
