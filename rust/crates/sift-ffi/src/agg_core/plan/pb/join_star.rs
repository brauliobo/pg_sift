//! Replaces `src/host_pg/plan_bridge_join_star.c`:
//! star-join fact scan keys, lateral `generate_series` planning, semi-join
//! distinct right-side paths, dimension raise-order proofs, unnest containment
//! flag rewriting, and lazy star-dimension index matching.

use core::ffi::{c_int, c_void};
use core::ptr;
use core::slice;
use sift_abi::pg::{DATEOID, INT2OID, INT4OID, INT8OID, TIMESTAMPOID, TIMESTAMPTZOID};

use sift_host::SiftError;
use sift_planner::{
    semi_rel_too_small, series_cost_exact as series_cost, star_fit_int_keys, star_fit_int_ranges,
    truth_apply_op, truth_passes_mask,
};

use crate::agg_core::plan::star_abi::{
    CSiftStarDim, CSiftStarPush, CSiftStarRange, SSC_INT, SSC_STR, SSP_EXACT, SSP_NONE, SSP_RANGE,
    SSP_RANGE_LIST,
};
use crate::agg_core::plan::star_push::sift_star_push;
use crate::r3_aex_ffi::agg_abi::CSiftAggXDim;
use crate::r3_aex_ffi::star_lazy_index_ffi::{
    sift_rs_star_lazy_const_op_ok, sift_rs_star_lazy_match_index_keys_at,
};

use super::core_bridge::plan_fact_ok_rs;
use super::{
    PB_CALL_JOIN_DIM_ALWAYS_READ, PB_CALL_JOIN_DIM_QUALS_RAISE, PB_CALL_JOIN_DIM_RAISES,
    PB_CALL_JOIN_ECLASSES_RAISE, PB_CALL_JOIN_FACT_PROBE_QUALS, PB_CALL_JOIN_MEMOIZE_RAISE,
    PB_CALL_JOIN_PATH_READ_FIRST, PB_CALL_JOIN_REL_RAISES, PB_CALL_SEMI_PATHS,
    PB_CALL_SERIES_COLUMN, PB_CALL_SERIES_QUALS, PB_CALL_SERIES_RTE, PB_CALL_SERIES_SEED,
    PB_CALL_STAR_FIT_PUSH, PB_CALL_STAR_FIT_RAW_PUSH, PB_CALL_STAR_LAZY_MATCH_CONST,
    PB_CALL_STAR_LAZY_MATCH_KEYS, PB_CALL_STAR_LAZY_RESOLVE_IOS, PB_CALL_STAR_LAZY_REWRITE_IOS,
    PB_CALL_STAR_LAZY_SET_INDEX, PB_CALL_STAR_SCAN_KEYS, PB_CALL_TESTS_CONTAINS_QUALS,
    PB_CALL_TESTS_SPLIT, PBO_EXPR_EXTRACT, PBO_JOIN_STAR_PG, PBO_SIFT_PLAN_CALL, PBQ_CONST_INFO,
    PBQ_GUC_COSTS, PBQ_GUC_FLAGS, PBQ_MISC_NODE_INFO, PBQ_OP_FUNC_INFO, PBQ_PATH_INFO,
    PBQ_PLANNER_INFO, PBQ_PLANNER_REL, PBQ_PLANNER_RT, PBQ_QUERY_INFO, PBQ_REL_INFO, PBQ_RTE_INFO,
    PBQ_VAR_INFO, SiftPbLeafArgs, TAG_CONST, TAG_FUNCEXPR, TAG_OPEXPR, TAG_VAR, bms_membership,
    bms_next_member, list_len, list_nth, node_tag, pb_op, pb_q, pg_cat_oid, pg_copy_object,
    pg_equal, pg_expr_mut, pg_pred,
};

use crate::abi::consts::{JOIN_UNIQUE_INNER, JOIN_UNIQUE_OUTER};
use crate::agg_core::plan::consts::{BMS_SINGLETON, CMD_SELECT, RELOPT_BASEREL, RTE_FUNCTION};
const BT_EQUAL_STRAT: c_int = 3;
const F_GEN_SERIES_I4_2: u64 = 1067;
const F_GEN_SERIES_I4_3: u64 = 1066;
const F_GEN_SERIES_I8_2: u64 = 1069;
const F_GEN_SERIES_I8_3: u64 = 1068;

/// Direct C-ABI replacement for `sift_agg_series_cost` (non-throwing).
#[unsafe(no_mangle)]
pub extern "C" fn sift_agg_series_cost(pairs: f64) -> f64 {
    let gc = super::pb_q0(PBQ_GUC_COSTS);
    series_cost(pairs, gc.d[0])
}

// ============================================================================
// 1. Star-Join Fact Scan Keys
// ============================================================================

fn int_key_type(t: u32) -> bool {
    matches!(
        t,
        INT2OID | INT4OID | INT8OID | DATEOID | TIMESTAMPOID | TIMESTAMPTZOID
    )
}

fn plain_int_type(t: u32) -> bool {
    matches!(t, INT2OID | INT4OID | INT8OID)
}

fn star_fit_push_rs(
    xd_p: *const c_void,
    d_p: *const c_void,
    k: i32,
    raw_push: *const c_void,
    out_p: *mut c_void,
) -> Result<bool, SiftError> {
    // SAFETY: caller provides valid `SiftAggXDim`, `SiftStarDim`, `SiftStarPush` pointers.
    let xd = unsafe { &*xd_p.cast::<CSiftAggXDim>() };
    let d = unsafe { &*d_p.cast::<CSiftStarDim>() };
    let ku = k as usize;
    let typid = xd.ftype[ku];
    let is_period = matches!(xd.mode, 5 | 8 | 9 | 10 | 12); // sift_star_period
    let ktype = if is_period {
        pg_cat_oid(18, xd.ktype[ku] as u64, 0, 0, 0)? as u32 // get_range_subtype
    } else {
        xd.ktype[ku]
    };
    let is_int = d.shape.kcls[ku] == SSC_INT;
    let pushable = if is_int {
        int_key_type(typid)
    } else if d.shape.kcls[ku] == SSC_STR {
        let mut na = SiftPbLeafArgs::default();
        na.u[0] = 0; // sift_agg_type_native(typid) || get_typlen(typid) > 0
        na.u[1] = typid as u64;
        pb_op(PBO_JOIN_STAR_PG, &mut na)?;
        na.u[0] != 0
    } else {
        false
    };
    if ktype == 0
        || (typid != ktype && !(plain_int_type(typid) && plain_int_type(ktype)))
        || !pushable
    {
        return Ok(false);
    }
    let mut push = if raw_push.is_null() {
        unsafe { sift_star_push(d_p.cast(), k) }
    } else {
        unsafe { *raw_push.cast::<CSiftStarPush>() }
    };
    if is_int {
        let (tlo, thi) = match typid {
            INT2OID => (i16::MIN as i64, i16::MAX as i64),
            INT4OID | DATEOID => (i32::MIN as i64, i32::MAX as i64),
            _ => (i64::MIN, i64::MAX),
        };
        let nk = push.nkeys as usize;
        let mut ma = SiftPbLeafArgs::default();
        ma.u[0] = 3; // palloc
        ma.u[1] = (nk.max(1) * core::mem::size_of::<i64>()) as u64;
        pb_op(super::PBO_MEM, &mut ma)?;
        let dst_keys = ma.p[0].cast::<i64>();
        let tmp_vec: Vec<i64>;
        let src_slice: &[i64] = if nk == 0 {
            &[]
        } else if !push.keys.is_null() {
            unsafe { slice::from_raw_parts(push.keys, nk) }
        } else {
            let rows = unsafe { slice::from_raw_parts(push.rows, nk) };
            let col = d.col[ku];
            tmp_vec = rows
                .iter()
                .map(|&r| unsafe { *col.add(r as usize) as i64 })
                .collect();
            &tmp_vec
        };
        let dst_slice = unsafe { slice::from_raw_parts_mut(dst_keys, nk.max(1)) };
        push.nkeys = if nk > 0 {
            star_fit_int_keys(src_slice, tlo, thi, &mut dst_slice[..nk]) as u32
        } else {
            0
        };
        push.keys = dst_keys;
        if push.kind == SSP_RANGE_LIST {
            let nr_in = push.nranges.max(0) as usize;
            let mut rlos = Vec::with_capacity(nr_in);
            let mut rhis = Vec::with_capacity(nr_in);
            for i in 0..nr_in {
                let r = unsafe { *push.ranges.add(i) };
                rlos.push(r.lo);
                rhis.push(r.hi);
            }
            let nr = star_fit_int_ranges(&mut rlos, &mut rhis, tlo, thi);
            for i in 0..nr {
                unsafe {
                    *push.ranges.add(i) = CSiftStarRange {
                        lo: rlos[i],
                        hi: rhis[i],
                    };
                }
            }
            push.nranges = nr as c_int;
            push.empty |= nr == 0;
            if nr == 1 {
                push.kind = SSP_RANGE;
            }
            push.lo = if nr > 0 { rlos[0] } else { 1 };
            push.hi = if nr > 0 { rhis[nr - 1] } else { 0 };
        } else {
            push.lo = push.lo.max(tlo);
            push.hi = push.hi.min(thi);
            push.empty |= push.kind != SSP_NONE && push.lo > push.hi;
        }
    }
    let out = unsafe { &mut *out_p.cast::<CSiftStarPush>() };
    *out = if !push.empty {
        push
    } else if is_int {
        CSiftStarPush {
            kind: SSP_RANGE,
            lo: 1,
            hi: 0,
            empty: true,
            ..Default::default()
        }
    } else {
        CSiftStarPush {
            kind: SSP_EXACT,
            empty: true,
            ..Default::default()
        }
    };
    Ok(out.kind != SSP_NONE)
}

// ============================================================================
// 2. Lateral generate_series & Semi-Join Paths
// ============================================================================

fn series_bound_ok(
    root: *mut c_void,
    fact_relids: *const c_void,
    e: *const c_void,
) -> Result<bool, SiftError> {
    let ex = super::pb_op3(
        PBO_EXPR_EXTRACT,
        2,
        root,
        e.cast_mut(),
        fact_relids.cast_mut(),
    )?;
    if ex.u[0] == 0 {
        return Ok(false);
    }
    Ok(
        !pg_pred(4, e, ptr::null(), 0)? // !contain_volatile_functions
        && !pg_pred(6, e, ptr::null(), 0)? // !expression_returns_set
        && !pg_pred(5, e, ptr::null(), 0)?,
    ) // !contain_subplans
}

fn series_step_of(fn_expr: *const c_void) -> Option<i64> {
    let fi = super::pb_q1(PBQ_OP_FUNC_INFO, fn_expr.cast_mut());
    if list_len(fi.p[0]) != 3 {
        return Some(1);
    }
    let c = list_nth(fi.p[0], 2);
    if node_tag(c) != TAG_CONST {
        return None;
    }
    let ci = super::pb_q1(PBQ_CONST_INFO, c);
    if ci.u[1] != 0 || ci.i[0] == 0 {
        None
    } else {
        Some(ci.i[0])
    }
}

fn series_rte_rs(
    root: *mut c_void,
    fact: *const c_void,
    rel: *const c_void,
    fn_out: *mut *const c_void,
) -> Result<bool, SiftError> {
    let (mut fri, mut ri) = (SiftPbLeafArgs::default(), SiftPbLeafArgs::default());
    fri.p[0] = fact.cast_mut();
    ri.p[0] = rel.cast_mut();
    pb_q(PBQ_REL_INFO, &mut fri);
    pb_q(PBQ_REL_INFO, &mut ri);
    let rta = super::pb_q_sub(PBQ_PLANNER_RT, root, ri.u[1]);
    let rti = super::pb_q1(PBQ_RTE_INFO, rta.p[0]);
    if ri.u[0] != RELOPT_BASEREL
        || rti.u[0] != RTE_FUNCTION
        || (rti.u[2] & 8) != 0
        || list_len(rti.p[3]) != 1
    {
        return Ok(false);
    }
    let mut eq = SiftPbLeafArgs::default();
    eq.u[0] = 0; // bms_equal(rel->lateral_relids, fact->relids)
    eq.p[0] = ri.p[2];
    eq.p[1] = fri.p[0];
    if pb_q(super::PBQ_BMS_REL, &mut eq) == 0 {
        return Ok(false);
    }
    let mi = super::pb_q_sub(PBQ_MISC_NODE_INFO, list_nth(rti.p[3], 0), 5);
    let f = mi.p[0];
    if node_tag(f) != TAG_FUNCEXPR {
        return Ok(false);
    }
    let fi = super::pb_q1(PBQ_OP_FUNC_INFO, f);
    if !matches!(
        fi.u[1],
        F_GEN_SERIES_I4_2 | F_GEN_SERIES_I4_3 | F_GEN_SERIES_I8_2 | F_GEN_SERIES_I8_3
    ) {
        return Ok(false);
    }
    if !series_bound_ok(root, fri.p[0], list_nth(fi.p[0], 0))?
        || !series_bound_ok(root, fri.p[0], list_nth(fi.p[0], 1))?
        || series_step_of(f).is_none()
    {
        return Ok(false);
    }
    // SAFETY: caller provides writable `fn_out`.
    unsafe { *fn_out = f };
    Ok(true)
}

fn semi_paths_rs(
    root: *mut c_void,
    joinrel: *mut c_void,
    outerrel: *mut c_void,
    innerrel: *mut c_void,
    jointype: u64,
    extra: *mut c_void,
) -> Result<(), SiftError> {
    if jointype != JOIN_UNIQUE_INNER && jointype != JOIN_UNIQUE_OUTER {
        return Ok(());
    }
    let gf = super::pb_q0(PBQ_GUC_FLAGS);
    if (gf.u[0] & 1) == 0 || (gf.u[0] & 2) != 0 {
        return Ok(());
    }
    let force = (gf.u[0] & (1 << 4)) != 0;
    let pi = super::pb_q1(PBQ_PLANNER_INFO, root);
    let qi = super::pb_q1(PBQ_QUERY_INFO, pi.p[0]);
    if qi.u[0] != CMD_SELECT || !pi.p[3].is_null() {
        return Ok(());
    }
    let other = if jointype == JOIN_UNIQUE_INNER {
        outerrel
    } else {
        innerrel
    };
    let chk = super::pb_op3(PBO_JOIN_STAR_PG, 6, root, other, extra)?;
    if chk.u[0] == 0 {
        return Ok(());
    }
    let rel = chk.p[0];
    if !plan_fact_ok_rs(root, rel)? {
        return Ok(());
    }
    let ri = super::pb_q1(PBQ_REL_INFO, rel);
    if semi_rel_too_small(force, ri.u[3] as f64, ri.d[0]) {
        return Ok(());
    }
    let mut em = SiftPbLeafArgs::default();
    em.u[0] = 7; // verify target exprs + rels_have_index + build keys RelOptInfo + sift_agg_scan_paths + add_semi_hash_join
    em.p[0] = root;
    em.p[1] = joinrel;
    em.p[2] = other;
    em.p[3] = rel;
    em.p[4] = extra;
    em.u[1] = jointype;
    pb_op(PBO_JOIN_STAR_PG, &mut em)
}

// ============================================================================
// 4. Dimension Raise-Order Proofs
// ============================================================================

fn join_rel_raises_rs(
    root: *mut c_void,
    rel: *const c_void,
    rels: *mut c_void,
) -> Result<bool, SiftError> {
    super::join_star_ext::join_rel_raises_impl(root, rel, rels)
}

pub(crate) fn join_eclasses_raise_rs(
    root: *mut c_void,
    rels: *mut c_void,
) -> Result<bool, SiftError> {
    let a = super::pb_op2(PBO_JOIN_STAR_PG, 9, root, rels)?;
    Ok(a.u[0] != 0)
}

fn join_dim_quals_raise_rs(root: *mut c_void, rels: *mut c_void) -> Result<bool, SiftError> {
    if join_eclasses_raise_rs(root, rels)? {
        return Ok(true);
    }
    let mut r = -1;
    loop {
        r = bms_next_member(rels, r);
        if r < 0 {
            break;
        }
        let pr = super::pb_q_i0(PBQ_PLANNER_REL, root, r as i64);
        if !pr.p[0].is_null() && join_rel_raises_rs(root, pr.p[0], rels)? {
            return Ok(true);
        }
    }
    Ok(false)
}

fn join_path_always_read_first_rs(
    root: *mut c_void,
    p: *mut c_void,
    dim_rels: *mut c_void,
    need_block: bool,
) -> Result<bool, SiftError> {
    if p.is_null() {
        return Ok(false);
    }
    let pi = super::pb_q1(PBQ_PATH_INFO, p);
    if !pi.p[1].is_null() {
        return Ok(false);
    }
    let mut ca = SiftPbLeafArgs::default();
    ca.u[0] = 10; // sip check + whole_input + scan_path + join_path helpers
    ca.p[0] = root;
    ca.p[1] = p;
    ca.p[2] = dim_rels;
    ca.u[1] = u64::from(need_block);
    pb_op(PBO_JOIN_STAR_PG, &mut ca)?;
    match ca.u[0] {
        0 => Ok(false),
        1 => Ok(true),
        2 => join_path_always_read_first_rs(root, ca.p[0], dim_rels, ca.u[1] != 0),
        _ => Ok(false),
    }
}

fn join_dim_always_read_rs(
    root: *mut c_void,
    out_rel: *mut c_void,
    dim_rels: *mut c_void,
) -> Result<bool, SiftError> {
    if bms_membership(dim_rels) != BMS_SINGLETON {
        return Ok(false);
    }
    let ca = super::pb_op2(PBO_JOIN_STAR_PG, 11, root, out_rel)?;
    let paths = ca.p[0];
    let need_block = ca.u[0] != 0;
    if paths.is_null() {
        return Ok(false);
    }
    for i in 0..list_len(paths) {
        if !join_path_always_read_first_rs(root, list_nth(paths, i), dim_rels, need_block)? {
            return Ok(false);
        }
    }
    Ok(true)
}

// ============================================================================
// 5. Unnest Containment Flag Rewriting & Lazy Star Index Matching
// ============================================================================

fn truth_under(n: *const c_void, v: &mut [u8; 3]) -> Result<*const c_void, SiftError> {
    let ta = super::pb_op1(PBO_JOIN_STAR_PG, 15, n.cast_mut())?;
    if ta.p[0].is_null() {
        *v = [0, 1, 2];
        return Ok(n);
    }
    let c = truth_under(ta.p[0], v)?;
    truth_apply_op(ta.u[0] == 0, ta.u[1] as u8, v);
    Ok(c)
}

fn tests_contains_quals_rs(
    p: *mut c_void,
    clause: *const c_void,
    rest_out: *mut *mut c_void,
) -> Result<*mut c_void, SiftError> {
    let mut tv = [0u8; 3];
    let c = truth_under(clause, &mut tv)?;
    let passes = truth_passes_mask(tv);
    let mut qa = SiftPbLeafArgs::default();
    qa.u[0] = 16; // member_flags + passes switch build
    qa.p[0] = p;
    qa.p[1] = c.cast_mut();
    qa.p[2] = rest_out.cast();
    qa.u[1] = passes as u64;
    pb_op(PBO_JOIN_STAR_PG, &mut qa)?;
    Ok(qa.p[0])
}

fn star_lazy_rewrite_ios_mut(
    node: *mut c_void,
    ctx: *mut c_void,
) -> Result<*mut c_void, SiftError> {
    if node.is_null() {
        return Ok(ptr::null_mut());
    }
    if node_tag(node) == TAG_VAR {
        let vi = super::pb_q1(PBQ_VAR_INFO, node);
        if vi.u[0] == u64::from((-3i32) as u32) {
            // INDEX_VAR
            let mut ex = SiftPbLeafArgs::default();
            ex.u[0] = 16; // get_tle_by_resno(ctx, varattno)
            ex.p[0] = ctx;
            ex.i[0] = vi.i[0];
            pb_op(PBO_EXPR_EXTRACT, &mut ex)?;
            if !ex.p[0].is_null() {
                let ti = super::pb_q1(super::PBQ_TLE_INFO, ex.p[0]);
                return pg_copy_object(ti.p[0]);
            }
            return pg_copy_object(node);
        }
    }
    pg_expr_mut(node, &mut |child| star_lazy_rewrite_ios_mut(child, ctx))
}

fn star_lazy_match_const_col_rs(
    ix: *mut c_void,
    col: i32,
    ix_expr: *const c_void,
    scanrelid: u32,
    static_quals: *mut c_void,
    skey_out: *mut c_void,
) -> Result<bool, SiftError> {
    let mut ii = SiftPbLeafArgs::default();
    ii.u[0] = 18; // read attno, opfamily[col], indcollation[col] from Relation ix
    ii.p[0] = ix;
    ii.i[0] = col as i64;
    pb_op(PBO_JOIN_STAR_PG, &mut ii)?;
    let attno = ii.i[0] as i16;
    let opfamily = ii.u[0] as u32;
    let indcoll = ii.u[1] as u32;

    for i in 0..list_len(static_quals) {
        let q = list_nth(static_quals, i);
        if node_tag(q) != TAG_OPEXPR {
            continue;
        }
        let oi = super::pb_q1(PBQ_OP_FUNC_INFO, q);
        if list_len(oi.p[0]) != 2 {
            continue;
        }
        for side in 0..2 {
            let st = super::pb_op2(
                PBO_SIFT_PLAN_CALL,
                5,
                list_nth(oi.p[0], side),
                list_nth(oi.p[0], 1 - side),
            )?;
            let lhs = st.p[0];
            let rhs = st.p[1];
            if lhs.is_null() || rhs.is_null() || node_tag(rhs) != TAG_CONST {
                continue;
            }
            let ci = super::pb_q1(PBQ_CONST_INFO, rhs);
            if ci.u[1] != 0 {
                continue;
            }
            if attno > 0 {
                if node_tag(lhs) != TAG_VAR {
                    continue;
                }
                let vi = super::pb_q1(PBQ_VAR_INFO, lhs);
                if vi.u[0] as u32 != scanrelid || vi.i[0] as i16 != attno || vi.u[2] != 0 {
                    continue;
                }
            } else {
                if ix_expr.is_null() {
                    continue;
                }
                let sx = super::pb_op1(PBO_SIFT_PLAN_CALL, 5, ix_expr.cast_mut())?;
                if !pg_equal(lhs, sx.p[0])? {
                    continue;
                }
            }
            let opno = if side == 0 {
                oi.u[0] as u32
            } else {
                pg_cat_oid(14, oi.u[0], 0, 0, 0)? as u32 // get_commutator
            };
            let strat = if opno != 0 {
                pg_cat_oid(2, opno as u64, opfamily as u64, 0, 0)? as c_int
            } else {
                0
            };
            let proc = if opno != 0 {
                pg_cat_oid(0, opno as u64, 0, 0, 0)? as u32
            } else {
                0
            };
            if !sift_rs_star_lazy_const_op_ok(
                opno,
                strat,
                BT_EQUAL_STRAT,
                indcoll,
                oi.u[2] as u32,
                proc,
            ) {
                continue;
            }
            if !skey_out.is_null() {
                let mut sk = SiftPbLeafArgs::default();
                sk.u[0] = 19; // ScanKeyInit(skey_out, col+1, BT_EQUAL, proc, datumCopy(cst)) + collation
                sk.p[0] = skey_out;
                sk.p[1] = rhs;
                sk.i[0] = (col + 1) as i64;
                sk.u[1] = proc as u64;
                sk.u[2] = indcoll as u64;
                pb_op(PBO_JOIN_STAR_PG, &mut sk)?;
            }
            return Ok(true);
        }
    }
    Ok(false)
}

pub(crate) fn dispatch(op: u32, a: &mut SiftPbLeafArgs) -> Result<(), SiftError> {
    match op {
        PB_CALL_STAR_FIT_RAW_PUSH => {
            a.u[0] = u64::from(star_fit_push_rs(
                a.p[0],
                a.p[1],
                a.i[0] as i32,
                a.p[2],
                a.p[3],
            )?);
            Ok(())
        }
        PB_CALL_STAR_FIT_PUSH => {
            a.u[0] = u64::from(star_fit_push_rs(
                a.p[0],
                a.p[1],
                a.i[0] as i32,
                ptr::null(),
                a.p[2],
            )?);
            Ok(())
        }
        PB_CALL_STAR_SCAN_KEYS => {
            let sk = super::pb_op_run(
                PBO_JOIN_STAR_PG,
                SiftPbLeafArgs {
                    u: [3, a.u[0], 0, 0, 0, 0, 0, 0],
                    p: [
                        a.p[0],
                        a.p[1],
                        a.p[2],
                        a.p[3],
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                    ],
                    i: [a.i[0], 0, 0, 0],
                    ..Default::default()
                },
            )?;
            a.p[0] = sk.p[0];
            Ok(())
        }
        PB_CALL_SERIES_RTE => super::set_b(a, series_rte_rs(a.p[0], a.p[1], a.p[2], a.p[3].cast())),
        PB_CALL_SERIES_SEED => {
            let ss = super::pb_op_run(
                PBO_JOIN_STAR_PG,
                SiftPbLeafArgs {
                    u: [4, a.u[0], 0, 0, 0, 0, 0, 0],
                    p: [
                        a.p[0],
                        a.p[1],
                        a.p[2],
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                    ],
                    ..Default::default()
                },
            )?;
            a.u[0] = ss.u[0];
            Ok(())
        }
        PB_CALL_SERIES_COLUMN | PB_CALL_SERIES_QUALS => {
            let sub = if op == PB_CALL_SERIES_COLUMN { 5 } else { 14 };
            super::set_u(
                a,
                super::pb_op3(PBO_JOIN_STAR_PG, sub, a.p[0], a.p[1], a.p[2]).map(|r| r.u[0]),
            )
        }
        PB_CALL_SEMI_PATHS => semi_paths_rs(a.p[0], a.p[1], a.p[2], a.p[3], a.u[0], a.p[4]),
        PB_CALL_JOIN_REL_RAISES => super::set_b(a, join_rel_raises_rs(a.p[0], a.p[1], a.p[2])),
        PB_CALL_JOIN_ECLASSES_RAISE => super::set_b(a, join_eclasses_raise_rs(a.p[0], a.p[1])),
        PB_CALL_JOIN_DIM_QUALS_RAISE => super::set_b(a, join_dim_quals_raise_rs(a.p[0], a.p[1])),
        PB_CALL_JOIN_PATH_READ_FIRST => super::set_b(
            a,
            join_path_always_read_first_rs(a.p[0], a.p[1], a.p[2], a.u[0] != 0),
        ),
        PB_CALL_JOIN_DIM_ALWAYS_READ => {
            super::set_b(a, join_dim_always_read_rs(a.p[0], a.p[1], a.p[2]))
        }
        PB_CALL_JOIN_FACT_PROBE_QUALS | PB_CALL_JOIN_DIM_RAISES => {
            let ja = super::pb_op3(
                PBO_JOIN_STAR_PG,
                if op == PB_CALL_JOIN_FACT_PROBE_QUALS {
                    12
                } else {
                    13
                },
                a.p[0],
                a.p[1],
                a.p[2],
            )?;
            a.p[0] = ja.p[0];
            a.u[0] = ja.u[0];
            Ok(())
        }
        PB_CALL_JOIN_MEMOIZE_RAISE => {
            a.u[0] = u64::from(super::join_star_ext::join_memoize_params_may_raise_impl(
                a.p[0], a.p[1],
            )?);
            Ok(())
        }
        PB_CALL_TESTS_SPLIT => {
            a.p[0] = super::join_star_ext::tests_split_impl(a.p[0], a.p[1])?;
            Ok(())
        }
        PB_CALL_TESTS_CONTAINS_QUALS => {
            a.p[0] = tests_contains_quals_rs(a.p[0], a.p[1], a.p[2].cast())?;
            Ok(())
        }
        PB_CALL_STAR_LAZY_RESOLVE_IOS => {
            let ra = super::pb_op2(PBO_JOIN_STAR_PG, 20, a.p[0], a.p[1])?;
            a.p[0] = ra.p[0];
            Ok(())
        }
        PB_CALL_STAR_LAZY_REWRITE_IOS => {
            a.p[0] = star_lazy_rewrite_ios_mut(a.p[0], a.p[1])?;
            Ok(())
        }
        PB_CALL_STAR_LAZY_MATCH_KEYS => {
            let ma = super::pb_op1(PBO_JOIN_STAR_PG, 21, a.p[0])?;
            // SAFETY: caller pointers are valid for `nkeys` elements.
            let ok = unsafe {
                sift_rs_star_lazy_match_index_keys_at(
                    ma.i[0] as c_int,
                    a.i[0] as c_int,
                    a.i[1] as c_int,
                    ma.p[0].cast(),
                    ma.p[1].cast(),
                    a.p[1].cast(),
                    a.p[2].cast(),
                    a.p[3].cast(),
                    a.p[4].cast(),
                    a.p[5].cast(),
                    Some(pb_lazy_resolve_eq_cb),
                    a.p[0],
                )
            };
            a.u[0] = u64::from(ok);
            Ok(())
        }
        PB_CALL_STAR_LAZY_MATCH_CONST => {
            a.u[0] = u64::from(star_lazy_match_const_col_rs(
                a.p[0],
                a.i[0] as i32,
                a.p[1],
                a.u[0] as u32,
                a.p[2],
                a.p[3],
            )?);
            Ok(())
        }
        PB_CALL_STAR_LAZY_SET_INDEX => {
            let mut sa = SiftPbLeafArgs::default();
            sa.u[0] = 23;
            sa.p[0] = a.p[0];
            sa.p[1] = a.p[1];
            sa.p[2] = a.p[2];
            sa.p[3] = a.p[3];
            sa.p[4] = a.p[4];
            sa.i[0] = a.i[0];
            sa.i[1] = a.i[1];
            pb_op(PBO_JOIN_STAR_PG, &mut sa)
        }
        _ => Err(SiftError::InvalidParam {
            msg: format!("unknown join_star op {op}"),
        }),
    }
}

unsafe extern "C" fn pb_lazy_resolve_eq_cb(ctx: *mut c_void, ic: c_int, key_typid: u32) -> u32 {
    use crate::agg_plan_ffi::ap_fds::{FD_RELATIONDATA_RD_OPCINTYPE, FD_RELATIONDATA_RD_OPFAMILY};
    use crate::agg_plan_ffi::ap_host::{SiftApArgs, ap_op, arr_rw, fd_get};
    let opf = arr_rw(
        fd_get(ctx, FD_RELATIONDATA_RD_OPFAMILY) as usize as *mut c_void,
        4,
        ic as u64,
        false,
        0,
    );
    let opc = arr_rw(
        fd_get(ctx, FD_RELATIONDATA_RD_OPCINTYPE) as usize as *mut c_void,
        4,
        ic as u64,
        false,
        0,
    );
    let mut oa = SiftApArgs::default();
    oa.u[0] = 10;
    oa.u[1] = opf;
    oa.u[2] = opc;
    oa.u[3] = u64::from(key_typid);
    oa.i[0] = 3;
    let Ok(()) = ap_op(102, &mut oa) else {
        return 0;
    };
    let mut eq = oa.u[0];
    if eq == 0 {
        let mut o2 = SiftApArgs::default();
        o2.u[0] = 10;
        o2.u[1] = opf;
        o2.u[2] = u64::from(key_typid);
        o2.u[3] = u64::from(key_typid);
        o2.i[0] = 3;
        let Ok(()) = ap_op(102, &mut o2) else {
            return 0;
        };
        eq = o2.u[0];
    }
    if eq == 0 {
        return 0;
    }
    let mut oc = SiftApArgs::default();
    oc.u[0] = 4;
    oc.u[1] = eq;
    if ap_op(102, &mut oc).is_ok() {
        oc.u[0] as u32
    } else {
        0
    }
}
