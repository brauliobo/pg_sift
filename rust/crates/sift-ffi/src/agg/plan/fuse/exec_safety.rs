//! Live C-ABI cutover for `src/agg/fuse/safety_int.h` (replaces `src/host_pg/agg_exec_fuse_safety.c`).

use core::ffi::c_void;
use core::ptr;

use sift_host::SiftError;
use sift_ht::fuse_plan::{
    FusePlanHost, FusePlanWalker, InitPlanView, PlanId, PlanNodeView, fuse_index_meta_raises,
    fuse_win_op_raises,
};

use crate::r3_core_ffi::host_cb::pg_op;

use crate::agg::plan::node::{
    CoreAArgs, FIRST_NORMAL_OBJECT_ID, ca_op, pg_bms_add, pg_bms_free, pg_bms_subset, pg_list_len,
    pg_list_nth, pg_list_nth_int, pg_list_nth_oid, rs_out,
};
use crate::agg::plan::order::first_path::{CSiftAggDistinctOn, distinct_on_res};

/// C-ABI mirror of `PlanRaiseWalk` (`src/agg/fuse/safety_int.h`).
#[repr(C)]
#[derive(Debug)]
pub struct CPlanRaiseWalk {
    pub estate: *mut c_void,
    pub planned: *const c_void,
    pub target_mask: u8,
    pub reject_volatile: bool,
    pub allow_cte_subplan: bool,
    pub visiting: *mut c_void,
    pub sub_memo: *mut u8,
}

/// C-ABI prefix of `SiftAggFuseArm` (`src/agg/fuse/fuse.h`).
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
    let a = crate::agg::plan::node::ca_call(22, 6, sub, n.cast_mut(), ptr::null_mut())?;
    Ok(match mode {
        0 => a.b[0],
        1 => a.b[1],
        _ => a.b[5],
    })
}

fn plan_exprs_hit(p: *const c_void, stmt: *const c_void, m: i32) -> Result<bool, SiftError> {
    let p0 = crate::agg::plan::node::ca_call(24, 0, 0, p.cast_mut(), stmt.cast_mut())?;
    let p1 = crate::agg::plan::node::ca_call(24, 1, 0, p.cast_mut(), ptr::null_mut())?;
    let kind = p1.w[3]; // Fuse plan kind code (1..18)
    match kind {
        1 => node_bad(p1.p[2], m), // Result
        2 => {
            Ok(node_bad(p1.p[2], m)? || node_bad(p1.p[3], m)? || (m == 0 && node_bad(p1.p[4], m)?))
        } // HashJoin
        3 => Ok(node_bad(p1.p[2], m)? || node_bad(p1.p[3], m)?), // MergeJoin
        4 => {
            // NestLoop
            if m == 0 {
                let np = pg_list_len(p1.p[3])?;
                for i in 0..np {
                    let mut pa = CoreAArgs::default();
                    pa.w[0] = 5;
                    pa.b[1] = true;
                    pa.p[3] = pg_list_nth(p1.p[3], i)?;
                    ca_op(24, &mut pa)?;
                    if node_bad(pa.p[2], m)? {
                        return Ok(true);
                    }
                }
            }
            node_bad(p1.p[2], m)
        }
        5 => {
            // Scans (IndexScan/IndexOnlyScan/BitmapIndexScan/BitmapHeapScan/TidScan/TidRangeScan/FunctionScan/ValuesScan)
            Ok(node_bad(p1.p[2], m)?
                || node_bad(p1.p[3], m)?
                || node_bad(p1.p[4], m)?
                || node_bad(p1.p[5], m)?)
        }
        7 => Ok(m == 0 && (node_bad(p1.p[2], m)? || node_bad(p1.p[3], m)?)), // Limit
        8 => {
            // WindowAgg / Memoize / Hash / Sort / ...
            // Hash: hashkeys in p1.p[2] always checked; WindowAgg/Memoize checked only for m == 0
            if p1.w[4] == 1 {
                node_bad(p1.p[2], m) // Hash
            } else if m == 0 && p1.w[4] == 2 {
                // WindowAgg: startOffset, endOffset, runCondition
                Ok(node_bad(p1.p[2], m)? || node_bad(p1.p[3], m)? || node_bad(p1.p[4], m)?)
            } else if m == 0 && p1.w[4] == 4 {
                // Memoize: param_exprs only (p1.p[3] is Oid *hashOperators, not a Node)
                node_bad(p1.p[2], m)
            } else {
                Ok(false)
            }
        }
        13 | 14 => Ok(m == 0 && node_bad(p0.p[7], m)?), // Append / MergeAppend part_prune
        15 => Ok(m == 0 && (node_bad(p1.p[2], m)? || node_bad(p1.p[3], m)?)), // CustomScan
        18 => Ok(m == 0 && node_bad(p1.p[2], m)?),      // TableFuncScan / SampleScan
        _ => Ok(false),
    }
}

fn plan_session_dep(ps: *mut c_void, visited: &mut Vec<usize>) -> Result<bool, SiftError> {
    let a = crate::agg::plan::node::ca_call(23, 0, 0, ps, ptr::null_mut())?;
    let plan = a.p[4];
    let stmt = a.p[5];
    let p0 = crate::agg::plan::node::ca_call(24, 0, 0, plan, ptr::null_mut())?;
    if node_bad(p0.p[4], 0)?
        || node_bad(p0.p[5], 0)?
        || node_bad(p0.p[6], 0)?
        || plan_exprs_hit(plan, stmt, 0)?
    {
        return Ok(true);
    }
    let b = crate::agg::plan::node::ca_call(23, 1, 0, ps, ptr::null_mut())?;
    if b.w[1] == 11 {
        // CteScanState
        let prod = b.p[1];
        if !visited.contains(&(prod as usize)) {
            visited.push(prod as usize);
            if plan_session_dep(prod, visited)? {
                return Ok(true);
            }
        }
    }
    if !b.p[3].is_null() {
        // Two-level custom scan inputs
        for i in 0..pg_list_len(b.p[3])? {
            if plan_session_dep(pg_list_nth(b.p[3], i)?, visited)? {
                return Ok(true);
            }
        }
    }
    let mut kids = CoreAArgs::default();
    kids.w[0] = 6;
    kids.w[1] = 2;
    kids.p[0] = ps;
    ca_op(21, &mut kids)?;
    let list = kids.p[2];
    for i in 0..pg_list_len(list)? {
        if plan_session_dep(pg_list_nth(list, i)?, visited)? {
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
        let a = crate::agg::plan::node::ca_call(23, 0, 0, arm, ptr::null_mut())?;
        let plan = a.p[4];
        let stmt = a.p[5];
        let p0 = crate::agg::plan::node::ca_call(24, 0, 0, plan, ptr::null_mut())?;
        if plan_exprs_hit(plan, stmt, 0)? || node_bad(p0.p[6], 0)? {
            return Ok(true);
        }
        let mut visited = Vec::new();
        let mut kids = CoreAArgs::default();
        kids.w[0] = 6;
        kids.w[1] = 2;
        kids.p[0] = arm;
        ca_op(21, &mut kids)?;
        let list = kids.p[2];
        for i in 0..pg_list_len(list)? {
            if plan_session_dep(pg_list_nth(list, i)?, &mut visited)? {
                return Ok(true);
            }
        }
        Ok(false)
    })
}

fn win_op_raises(op: u32) -> Result<bool, SiftError> {
    let opcode = if op != 0 {
        let mut a = CoreAArgs::default();
        a.w[0] = 1;
        a.w[2] = op;
        ca_op(17, &mut a)?;
        a.w[1]
    } else {
        0
    };
    Ok(fuse_win_op_raises(op, opcode))
}

fn type_user_compared(typid: u32) -> Result<bool, SiftError> {
    let mut a = CoreAArgs::default();
    a.s[0] = 2;
    a.w[1] = typid;
    ca_op(14, &mut a)?;
    Ok(a.b[0])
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
    for i in 0..(ncols as usize) {
        // SAFETY: `col_idx` and `ops` cover `ncols` entries.
        let att = unsafe { *col_idx.add(i) };
        let op = unsafe { *ops.add(i) };
        let mut a = CoreAArgs::default();
        a.w[0] = 3;
        a.p[0] = child.cast_mut();
        a.s[1] = i32::from(att);
        ca_op(24, &mut a)?;
        if !a.b[0] || win_op_raises(op)? || type_user_compared(a.w[1])? {
            return Ok(true);
        }
    }
    Ok(false)
}

fn plan_cols_bad(p: *const c_void, left: *const c_void) -> Result<bool, SiftError> {
    let p2 = crate::agg::plan::node::ca_call(24, 2, 0, p.cast_mut(), ptr::null_mut())?;
    if p2.s[0] <= 0 {
        return Ok(false);
    }
    // Skip Limit, MergeAppend, WindowAgg here (handled specifically in inspect_plan).
    let p1 = crate::agg::plan::node::ca_call(24, 1, 0, p.cast_mut(), ptr::null_mut())?;
    if matches!(p1.w[3], 7 | 14) || (p1.w[3] == 8 && p1.w[4] == 2) {
        return Ok(false);
    }
    cols_may_raise(left, p2.s[0], p2.p[1].cast::<i16>(), p2.p[2].cast::<u32>())
}

fn index_oid_may_raise(indexid: u32, allow_sc: bool) -> Result<bool, SiftError> {
    if indexid == 0 {
        return Ok(true);
    }
    let mut cls = [0u32; 64];
    let mut a = CoreAArgs::default();
    a.w[1] = indexid;
    a.p[0] = cls.as_mut_ptr().cast();
    a.s[2] = cls.len() as i32;
    a.b[4] = allow_sc;
    ca_op(15, &mut a)?;
    if !a.b[0] {
        return Ok(true);
    }
    let natts = a.s[1].max(0) as usize;
    let mut att_bad = vec![false; natts];
    for i in 1..=natts {
        let mut aa = CoreAArgs::default();
        aa.w[1] = indexid;
        aa.s[0] = i as i32;
        ca_op(16, &mut aa)?;
        att_bad[i - 1] = aa.b[0];
    }
    Ok(fuse_index_meta_raises(
        true,
        a.b[3],
        a.w[2],
        a.b[1],
        a.b[2],
        a.s[0],
        a.s[1],
        &cls[..(a.s[2].max(0) as usize)],
        &att_bad,
    ))
}

fn scan_relation_unsafe(pl: *const c_void, rv: bool, rel: u32) -> Result<bool, SiftError> {
    if !rv {
        return Ok(false);
    }
    let mut a = CoreAArgs::default();
    a.w[0] = 4;
    a.p[0] = pl.cast_mut();
    a.w[1] = rel;
    ca_op(24, &mut a)?;
    if a.b[0] {
        return Ok(true);
    }
    let apps = a.p[3];
    for i in 0..pg_list_len(apps)? {
        let aa = crate::agg::plan::node::ca_call_b(
            24,
            5,
            0,
            pg_list_nth(apps, i)?,
            ptr::null_mut(),
            true,
            false,
        )?;
        if aa.w[1] == rel && aa.w[2] != 0 {
            return Ok(true);
        }
    }
    Ok(false)
}

fn two_dim_may_raise(dm: *const c_void) -> Result<bool, SiftError> {
    let n = pg_list_len(dm)?;
    let ops = if n >= 4 {
        pg_list_nth(dm, 3)?
    } else {
        ptr::null_mut()
    };
    if (n >= 2 && node_bad(pg_list_nth(dm, 1)?, 1)?)
        || (n >= 3 && node_bad(pg_list_nth(dm, 2)?, 1)?)
        || (pg_list_len(ops)? >= 4 && node_bad(pg_list_nth(ops, 3)?, 1)?)
    {
        return Ok(true);
    }
    if !ops.is_null() {
        let op_list = pg_list_nth(ops, 0)?;
        for i in 0..pg_list_len(op_list)? {
            if pg_list_nth_oid(op_list, i)? >= FIRST_NORMAL_OBJECT_ID {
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
    let np = pg_list_len(priv_list)?;
    if np > 0 {
        let mut sa = CoreAArgs::default();
        sa.w[0] = 5;
        sa.p[0] = pg_list_nth(priv_list, 0)?;
        sa.w[1] = u32::from(mask);
        ca_op(24, &mut sa)?;
        if sa.b[0] {
            return Ok(true);
        }
    }
    if (np >= 2 && node_bad(pg_list_nth(priv_list, 1)?, 1)?)
        || (pg_list_len(dp)? >= 2 && node_bad(pg_list_nth(dp, 1)?, 1)?)
    {
        return Ok(true);
    }
    if np >= 4 {
        let s4 = pg_list_nth(priv_list, 3)?;
        for i in 0..pg_list_len(s4)? {
            let s = pg_list_nth(s4, i)?;
            if (pg_list_nth_int(s, 1)? as u32) >= FIRST_NORMAL_OBJECT_ID {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

struct RsFusePlanHost {
    estate: *mut c_void,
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
        let p0 = crate::agg::plan::node::ca_call(24, 0, 0, p.cast_mut(), self.planned.cast_mut())?;
        let p1 = crate::agg::plan::node::ca_call(24, 1, 0, p.cast_mut(), ptr::null_mut())?;
        let left = p0.p[2];
        let right = p0.p[3];
        let tlist = p0.p[4];
        let qual = p0.p[5];
        let init_plan = p0.p[6];

        let mut fl: u32 = 0;
        if node_bad(tlist, m)? || node_bad(qual, m)? {
            fl |= 1;
        }
        if plan_exprs_hit(p, self.planned, m)? || plan_cols_bad(p, left)? {
            fl |= 2;
        }
        if p0.b[0] {
            fl |= 1 << 12;
        }
        if !qual.is_null() || !init_plan.is_null() {
            fl |= 1 << 13;
        }
        if p0.b[1] {
            fl |= 1 << 14;
        }
        if node_bad(tlist, 1)? || node_bad(qual, 1)? {
            fl |= 1 << 16;
        }

        let kind = p1.w[3] as u8;
        let mut arm_mask = 0u8;
        let mut cte_id = 0i32;
        let mut two_ndims = 0i32;
        let mut subplan = ptr::null_mut();
        let mut list = ptr::null_mut();
        let mut list_len = 0usize;

        match kind {
            1 => {
                if !p1.p[2].is_null() {
                    fl |= 1 << 15;
                }
            }
            2 | 3 => {
                if p1.s[1] == 2 {
                    // JOIN_FULL
                    fl |= 1 << 3;
                }
                if plan_exprs_hit(p, self.planned, 1)? {
                    fl |= 1 << 17;
                }
            }
            4 => {
                if p1.s[1] == 0 && p1.p[2].is_null() {
                    fl |= 1 << 4;
                }
                let mut ps_bms = ptr::null_mut();
                for i in 0..pg_list_len(p1.p[3])? {
                    let (paramno, var) =
                        crate::agg::plan::node::nlp_param(pg_list_nth(p1.p[3], i)?)?;
                    if crate::agg::plan::node::ca_call(22, 6, 4, var, ptr::null_mut())?.b[5] {
                        fl |= 1 << 19;
                    }
                    ps_bms = pg_bms_add(ps_bms, paramno)?;
                }
                if !right.is_null() {
                    let rp = crate::agg::plan::node::ca_call(24, 0, 0, right, ptr::null_mut())?;
                    if pg_bms_subset(rp.p[1], ps_bms)? {
                        fl |= 1 << 20;
                    }
                }
                pg_bms_free(ps_bms)?;
            }
            5 => {
                if p1.w[2] > 0 && scan_relation_unsafe(self.planned, rv, p1.w[2])? {
                    fl |= 2;
                }
                if p1.w[1] != 0 {
                    if index_oid_may_raise(p1.w[1], allow_cte)? {
                        fl |= 2;
                    }
                    if (fl & 2) == 0 && !p1.p[6].is_null() {
                        for i in 0..pg_list_len(p1.p[6])? {
                            if win_op_raises(pg_list_nth_oid(p1.p[6], i)?)? {
                                fl |= 2;
                            }
                        }
                    }
                }
            }
            6 => {
                list = p1.p[6];
                list_len = pg_list_len(list)?;
            }
            7 => {
                let p2 = crate::agg::plan::node::ca_call(24, 2, 0, p.cast_mut(), ptr::null_mut())?;
                if p1.b[0] || cols_may_raise(left, p2.s[0], p2.p[1].cast(), p2.p[2].cast())? {
                    fl |= 2;
                }
            }
            8 => {
                if p1.w[4] == 2 {
                    // WindowAgg
                    let p2a =
                        crate::agg::plan::node::ca_call(24, 2, 0, p.cast_mut(), ptr::null_mut())?;
                    let p2b = crate::agg::plan::node::ca_call_b(
                        24,
                        2,
                        0,
                        p.cast_mut(),
                        ptr::null_mut(),
                        true,
                        false,
                    )?;
                    let rc_bad = if allow_cte {
                        p1.b[1]
                    } else {
                        !p1.p[4].is_null()
                    };
                    if p1.b[0]
                        || rc_bad
                        || cols_may_raise(left, p2a.s[0], p2a.p[1].cast(), p2a.p[2].cast())?
                        || cols_may_raise(left, p2b.s[0], p2b.p[1].cast(), p2b.p[2].cast())?
                    {
                        fl |= 2;
                    }
                } else if p1.w[4] == 3 {
                    // Sort
                    if left.is_null()
                        && right.is_null()
                        && qual.is_null()
                        && init_plan.is_null()
                        && !node_bad(tlist, m)?
                    {
                        fl |= 1 << 21;
                    }
                } else if p1.w[4] == 4 {
                    // Memoize
                    let mut bad = if rv {
                        node_bad(p1.p[2], 2)?
                    } else {
                        crate::agg::plan::node::ca_call(22, 6, 2, p1.p[2], ptr::null_mut())?.b[2]
                    };
                    let nkeys = p1.s[1];
                    if nkeys > 0 && (p1.p[3].is_null() || (pg_list_len(p1.p[2])? as i32) < nkeys) {
                        bad = true;
                    }
                    let hops = p1.p[3].cast::<u32>();
                    for i in 0..(nkeys.max(0) as usize) {
                        if bad {
                            break;
                        }
                        // SAFETY: `hops` covers `nkeys`.
                        let hop = unsafe { *hops.add(i) };
                        let e = pg_list_nth(p1.p[2], i)?;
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
                list = p1.p[6];
                list_len = pg_list_len(list)?;
            }
            11 => {
                subplan = p1.p[6];
            }
            12 => {
                cte_id = p1.s[1];
            }
            13 | 14 => {
                list = p1.p[6];
                list_len = pg_list_len(list)?;
                if p0.b[2] {
                    fl |= 4;
                }
                if kind == 14 {
                    let p2 =
                        crate::agg::plan::node::ca_call(24, 2, 0, p.cast_mut(), ptr::null_mut())?;
                    if p2.s[0] > 0 {
                        let mut bad = list_len == 0;
                        for i in 0..list_len {
                            let ch = pg_list_nth(list, i)?;
                            bad |= cols_may_raise(ch, p2.s[0], p2.p[1].cast(), p2.p[2].cast())?;
                        }
                        if bad {
                            fl |= 2;
                        }
                    }
                }
            }
            15 => {
                list = p1.p[6];
                list_len = pg_list_len(list)?;
                let mut d = CSiftAggDistinctOn::default();
                if distinct_on_res(p, &mut d)? {
                    fl |= 1 << 6;
                    if node_bad(p1.p[4], m)?
                        || cols_may_raise(d.input, d.nkey, d.key_att, d.key_eqop)?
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
                        let mut fa = CoreAArgs::default();
                        fa.w[0] = 5;
                        fa.b[1] = true;
                        fa.p[0] = self.estate;
                        fa.p[2] = p.cast_mut();
                        ca_op(24, &mut fa)?;
                        if fa.b[2] {
                            fl |= 1 << 7;
                            arm_mask = fa.w[2] as u8;
                        }
                    }
                    if p1.b[0] {
                        fl |= 1 << 8;
                    }
                    if !p1.p[3].is_null() {
                        fl |= 1 << 9;
                    }
                    if node_bad(p1.p[4], m)? {
                        fl |= 1 << 11;
                    }
                    if !allow_cte
                        || (p1.w[2] > 0 && scan_relation_unsafe(self.planned, rv, p1.w[2])?)
                        || node_bad(p1.p[2], m)?
                        || p1.b[1]
                    {
                        fl |= 1 << 10;
                    }
                    if p1.b[1]
                        || pg_op(8, p1.p[2] as usize as u64, 0, 0)? != 0
                        || pg_op(8, p1.p[4] as usize as u64, 0, 0)? != 0
                    {
                        fl |= 1 << 18;
                    }
                    if p1.b[3] {
                        fl |= 1 << 5;
                        if pg_list_len(p1.p[3])? >= 5 {
                            let dp = pg_list_nth(p1.p[3], 4)?;
                            if !dp.is_null() {
                                two_ndims = pg_list_len(pg_list_nth(dp, 0)?)? as i32;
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
            init_len: pg_list_len(init_plan)?,
        })
    }

    fn inspect_init(&mut self, list: PlanId, idx: usize) -> Result<InitPlanView, SiftError> {
        let sp = pg_list_nth(list.0 as usize as *const c_void, idx)?;
        let a = crate::agg::plan::node::ca_call(24, 4, 0, self.planned.cast_mut(), sp)?;
        let pid = a.s[0];
        let subplans = a.p[2];
        let sub = if !subplans.is_null() && pid >= 1 && (pid as usize) <= pg_list_len(subplans)? {
            pg_list_nth(subplans, (pid - 1) as usize)?
        } else {
            ptr::null_mut()
        };
        Ok(InitPlanView {
            kind_ok: a.b[0],
            use_hash_table: a.b[1],
            expr_raises: node_bad(a.p[4], 1)? || node_bad(a.p[5], 1)?,
            subplan: PlanId(sub as usize as u64),
        })
    }

    fn list_plan(&mut self, list: PlanId, idx: usize) -> Result<PlanId, SiftError> {
        Ok(PlanId(
            pg_list_nth(list.0 as usize as *const c_void, idx)? as usize as u64,
        ))
    }

    fn cte_subplan(&mut self, cte_id: i32) -> Result<PlanId, SiftError> {
        let a =
            crate::agg::plan::node::ca_call(24, 4, 0, self.planned.cast_mut(), ptr::null_mut())?;
        let subplans = a.p[2];
        if !subplans.is_null() && cte_id >= 1 && (cte_id as usize) <= pg_list_len(subplans)? {
            Ok(PlanId(
                pg_list_nth(subplans, (cte_id - 1) as usize)? as usize as u64,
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
        let p1 = crate::agg::plan::node::ca_call(
            24,
            1,
            0,
            plan.0 as usize as *mut c_void,
            ptr::null_mut(),
        )?;
        let mut sa = CoreAArgs::default();
        sa.w[0] = 5;
        sa.p[0] = p1.p[3];
        sa.w[1] = u32::from(target_mask);
        ca_op(24, &mut sa)?;
        Ok((sa.b[0], sa.b[1]))
    }

    fn two_level_raises(
        &mut self,
        plan: PlanId,
        target_mask: u8,
        dim_idx: i32,
    ) -> Result<bool, SiftError> {
        let p1 = crate::agg::plan::node::ca_call(
            24,
            1,
            0,
            plan.0 as usize as *mut c_void,
            ptr::null_mut(),
        )?;
        let priv_list = p1.p[3];
        let dp = if pg_list_len(priv_list)? >= 5 {
            pg_list_nth(priv_list, 4)?
        } else {
            ptr::null_mut()
        };
        let dims = if !dp.is_null() {
            pg_list_nth(dp, 0)?
        } else {
            ptr::null_mut()
        };
        if dim_idx >= 0 {
            return two_dim_may_raise(pg_list_nth(dims, dim_idx as usize)?);
        }
        if dim_idx == -2 {
            return two_post_may_raise(priv_list, dp, target_mask);
        }
        let mut bad = two_post_may_raise(priv_list, dp, target_mask)?;
        for i in 0..pg_list_len(dims)? {
            bad |= two_dim_may_raise(pg_list_nth(dims, i)?)?;
        }
        Ok(bad)
    }

    fn agg_chain_sort_cols_bad(&mut self, agg: PlanId, ch: PlanId) -> Result<bool, SiftError> {
        let p0 = crate::agg::plan::node::ca_call(
            24,
            0,
            0,
            agg.0 as usize as *mut c_void,
            ptr::null_mut(),
        )?;
        let p2 = crate::agg::plan::node::ca_call(
            24,
            2,
            0,
            ch.0 as usize as *mut c_void,
            ptr::null_mut(),
        )?;
        cols_may_raise(p0.p[2], p2.s[0], p2.p[1].cast(), p2.p[2].cast())
    }

    fn probe_spec_raises(&mut self, keys_cs: PlanId) -> Result<bool, SiftError> {
        let p1 = crate::agg::plan::node::ca_call(
            24,
            1,
            0,
            keys_cs.0 as usize as *mut c_void,
            ptr::null_mut(),
        )?;
        let mut sa = CoreAArgs::default();
        sa.w[0] = 5;
        sa.b[2] = true;
        sa.p[0] = p1.p[3];
        sa.p[1] = self.fact.cast_mut();
        ca_op(24, &mut sa)?;
        Ok(sa.b[0])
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
        let a = crate::agg::plan::node::ca_call(23, 0, 0, state.cast_mut(), ptr::null_mut())?;
        let mut host = RsFusePlanHost {
            estate: ptr::null_mut(),
            planned: a.p[5],
            fact,
        };
        let mut walker = FusePlanWalker::new(0, true, false);
        walker.lookup_skip_unsafe(&mut host, PlanId(a.p[4] as usize as u64), probed)
    })
}

/// Checks whether a subplan is guaranteed quiet (`sift_agg_subplan_is_quiet`).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_subplan_is_quiet(
    planned: *const c_void,
    plan: *const c_void,
) -> bool {
    rs_out(|| {
        if planned.is_null() || plan.is_null() {
            return Ok(false);
        }
        let p0 = crate::agg::plan::node::ca_call(24, 0, 0, plan.cast_mut(), ptr::null_mut())?;
        if p0.b[0] {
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
