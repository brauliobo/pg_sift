//! Replaces `src/host_pg/plan_bridge_join_star.c`:
//! star-join fact scan keys, lateral `generate_series` planning, semi-join
//! distinct right-side paths, dimension raise-order proofs, unnest containment
//! flag rewriting, and lazy star-dimension index matching.

use super::backend;
use super::backend::query;
use crate::plan::host::pg_leaf;
use crate::plan::pb::leaf_helpers::{pb_op_run, pb_op1, pb_op2, pb_op3, set_u};
use core::ffi::{c_int, c_void};
use core::ptr;
use core::slice;
use sift_abi::pg::{DATEOID, INT2OID, INT4OID, INT8OID, TIMESTAMPOID, TIMESTAMPTZOID};

use sift_host::SiftError;
use sift_planner::{
    semi_rel_too_small, series_cost_exact as series_cost, star_fit_int_keys, star_fit_int_ranges,
    truth_apply_op, truth_passes_mask,
};

use crate::hooks::{sift_rs_star_lazy_const_op_ok, sift_rs_star_lazy_match_index_keys_at};
use crate::plan::abi::star::{
    CSiftStarPush, CSiftStarRange, SSC_STR, SSP_EXACT, SSP_NONE, SSP_RANGE, SSP_RANGE_LIST,
};
use crate::plan::consts::SSC_INT;
use crate::plan::star::push::sift_star_push;
use sift_pg_agg_abi::agg::CSiftAggXDim;
use sift_pg_agg_abi::plan_star::CSiftStarDim;

use super::core_bridge::plan_fact_ok_rs;
use super::{
    SiftPbLeafArgs, bms_membership, bms_next_member, list_len, list_nth, node_tag, pg_cat_oid,
    pg_copy_object, pg_equal, pg_expr_mut,
};
use crate::plan::consts::{TAG_CONST, TAG_FUNCEXPR, TAG_OPEXPR, TAG_VAR};

use crate::abi::consts::{JOIN_UNIQUE_INNER, JOIN_UNIQUE_OUTER};
use crate::plan::consts::BT_EQUAL_STRAT_INT as BT_EQUAL_STRAT;
use crate::plan::consts::{BMS_SINGLETON, CMD_SELECT, RELOPT_BASEREL, RTE_FUNCTION};
const F_GEN_SERIES_I4_2: u64 = 1067;
const F_GEN_SERIES_I4_3: u64 = 1066;
const F_GEN_SERIES_I8_2: u64 = 1069;
const F_GEN_SERIES_I8_3: u64 = 1068;

/// Direct C-ABI replacement for `sift_agg_series_cost` (non-throwing).
pub extern "C" fn sift_agg_series_cost(pairs: f64) -> f64 {
    let gc = query::guc_costs();
    series_cost(pairs, gc.operator_cost)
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

pub(super) fn star_fit_push_rs(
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
        backend::jstar_fuse::op_jstar(&mut na)?;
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
        let dst_keys =
            pg_leaf::alloc((nk.max(1) * core::mem::size_of::<i64>()) as u64)?.cast::<i64>();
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
            for &r in unsafe { sift_pg_base::guard::opt_slice(push.ranges, nr_in) } {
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
    let ex = pb_op3(
        backend::core_ops::expr_extract,
        2,
        root,
        e.cast_mut(),
        fact_relids.cast_mut(),
    )?;
    if ex.u[0] == 0 {
        return Ok(false);
    }
    Ok(
        !(pg_leaf::ast_volatile(e.cast_mut())? != 0) // !contain_volatile_functions
        && !(pg_leaf::ast_returns_set(e.cast_mut())? != 0) // !expression_returns_set
        && !(pg_leaf::ast_subplans(e.cast_mut())? != 0),
    ) // !contain_subplans
}

fn series_step_of(fn_expr: *const c_void) -> Option<i64> {
    let fi = query::tail::op_func_info(fn_expr.cast_mut());
    if list_len(fi.args) != 3 {
        return Some(1);
    }
    let c = list_nth(fi.args, 2);
    if node_tag(c) != TAG_CONST {
        return None;
    }
    let ci = query::const_info(c);
    if ci.is_null != 0 || ci.integer == 0 {
        None
    } else {
        Some(ci.integer)
    }
}

pub(super) fn series_rte_rs(
    root: *mut c_void,
    fact: *const c_void,
    rel: *const c_void,
    fn_out: *mut *const c_void,
) -> Result<bool, SiftError> {
    let fri = query::rel_info(fact.cast_mut());
    let ri = query::rel_info(rel.cast_mut());
    let rta = query::planner_rt(root, ri.relid);
    let rti = query::rte_info(rta);
    if ri.kind != RELOPT_BASEREL
        || rti.kind != RTE_FUNCTION
        || (rti.flags & 8) != 0
        || list_len(rti.functions) != 1
    {
        return Ok(false);
    }
    if u64::from(
        crate::plan::host::client::bitmap(ri.lateral_relids)
            .equals(crate::plan::host::client::bitmap(fri.relids)),
    ) == 0
    {
        return Ok(false);
    }
    let mi = query::node_fields::range_function(list_nth(rti.functions, 0));
    let f = mi;
    if node_tag(f) != TAG_FUNCEXPR {
        return Ok(false);
    }
    let fi = query::tail::op_func_info(f);
    if !matches!(
        fi.function,
        F_GEN_SERIES_I4_2 | F_GEN_SERIES_I4_3 | F_GEN_SERIES_I8_2 | F_GEN_SERIES_I8_3
    ) {
        return Ok(false);
    }
    if !series_bound_ok(root, fri.relids, list_nth(fi.args, 0))?
        || !series_bound_ok(root, fri.relids, list_nth(fi.args, 1))?
        || series_step_of(f).is_none()
    {
        return Ok(false);
    }
    // SAFETY: caller provides writable `fn_out`.
    unsafe { *fn_out = f };
    Ok(true)
}

pub(super) fn semi_paths_rs(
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
    let gf = query::guc_flags();
    if (gf.flags & 1) == 0 || (gf.flags & 2) != 0 {
        return Ok(());
    }
    let force = (gf.flags & (1 << 4)) != 0;
    let pi = query::planner_info(root);
    let qi = query::query_info(pi.parse);
    if qi.command != CMD_SELECT || !pi.row_marks.is_null() {
        return Ok(());
    }
    let other = if jointype == JOIN_UNIQUE_INNER {
        outerrel
    } else {
        innerrel
    };
    let chk = pb_op3(backend::jstar_fuse::op_jstar, 6, root, other, extra)?;
    if chk.u[0] == 0 {
        return Ok(());
    }
    let rel = chk.p[0];
    if !plan_fact_ok_rs(root, rel)? {
        return Ok(());
    }
    let ri = query::rel_info(rel);
    if semi_rel_too_small(force, ri.pages as f64, ri.tuples) {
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
    backend::jstar_fuse::op_jstar(&mut em)
}

// ============================================================================
// 4. Dimension Raise-Order Proofs
// ============================================================================

pub(super) fn join_rel_raises_rs(
    root: *mut c_void,
    rel: *const c_void,
    rels: *mut c_void,
) -> Result<bool, SiftError> {
    super::join_safety::join_rel_raises_impl(root, rel, rels)
}

pub fn join_eclasses_raise_rs(root: *mut c_void, rels: *mut c_void) -> Result<bool, SiftError> {
    let a = pb_op2(backend::jstar_fuse::op_jstar, 9, root, rels)?;
    Ok(a.u[0] != 0)
}

pub(super) fn join_dim_quals_raise_rs(
    root: *mut c_void,
    rels: *mut c_void,
) -> Result<bool, SiftError> {
    if join_eclasses_raise_rs(root, rels)? {
        return Ok(true);
    }
    let mut r = -1;
    loop {
        r = bms_next_member(rels, r);
        if r < 0 {
            break;
        }
        let pr = query::planner_rel(root, r as i64);
        if !pr.is_null() && join_rel_raises_rs(root, pr, rels)? {
            return Ok(true);
        }
    }
    Ok(false)
}

pub(super) fn join_path_always_read_first_rs(
    root: *mut c_void,
    p: *mut c_void,
    dim_rels: *mut c_void,
    need_block: bool,
) -> Result<bool, SiftError> {
    if p.is_null() {
        return Ok(false);
    }
    let pi = query::tail::path_info(p);
    if !pi.params.is_null() {
        return Ok(false);
    }
    let mut ca = SiftPbLeafArgs::default();
    ca.u[0] = 10; // sip check + whole_input + scan_path + join_path helpers
    ca.p[0] = root;
    ca.p[1] = p;
    ca.p[2] = dim_rels;
    ca.u[1] = u64::from(need_block);
    backend::jstar_fuse::op_jstar(&mut ca)?;
    match ca.u[0] {
        0 => Ok(false),
        1 => Ok(true),
        2 => join_path_always_read_first_rs(root, ca.p[0], dim_rels, ca.u[1] != 0),
        _ => Ok(false),
    }
}

pub(super) fn join_dim_always_read_rs(
    root: *mut c_void,
    out_rel: *mut c_void,
    dim_rels: *mut c_void,
) -> Result<bool, SiftError> {
    if bms_membership(dim_rels) != BMS_SINGLETON {
        return Ok(false);
    }
    let ca = pb_op2(backend::jstar_fuse::op_jstar, 11, root, out_rel)?;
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
    let ta = pb_op1(backend::jstar_fuse::op_jstar, 15, n.cast_mut())?;
    if ta.p[0].is_null() {
        *v = [0, 1, 2];
        return Ok(n);
    }
    let c = truth_under(ta.p[0], v)?;
    truth_apply_op(ta.u[0] == 0, ta.u[1] as u8, v);
    Ok(c)
}

pub(super) fn tests_contains_quals_rs(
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
    backend::jstar_fuse::op_jstar(&mut qa)?;
    Ok(qa.p[0])
}

pub(super) fn star_lazy_rewrite_ios_mut(
    node: *mut c_void,
    ctx: *mut c_void,
) -> Result<*mut c_void, SiftError> {
    if node.is_null() {
        return Ok(ptr::null_mut());
    }
    if node_tag(node) == TAG_VAR {
        let vi = query::var_info(node);
        if vi.varno == u64::from((-3i32) as u32) {
            // INDEX_VAR
            let mut ex = SiftPbLeafArgs::default();
            ex.u[0] = 16; // get_tle_by_resno(ctx, varattno)
            ex.p[0] = ctx;
            ex.i[0] = vi.attno;
            backend::core_ops::expr_extract(&mut ex)?;
            if !ex.p[0].is_null() {
                let ti = query::tail::tle_info(ex.p[0]);
                return pg_copy_object(ti.expr);
            }
            return pg_copy_object(node);
        }
    }
    pg_expr_mut(node, &mut |child| star_lazy_rewrite_ios_mut(child, ctx))
}

pub(super) fn star_lazy_match_const_col_rs(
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
    backend::jstar_fuse::op_jstar(&mut ii)?;
    let attno = ii.i[0] as i16;
    let opfamily = ii.u[0] as u32;
    let indcoll = ii.u[1] as u32;

    for i in 0..list_len(static_quals) {
        let q = list_nth(static_quals, i);
        if node_tag(q) != TAG_OPEXPR {
            continue;
        }
        let oi = query::tail::op_func_info(q);
        if list_len(oi.args) != 2 {
            continue;
        }
        for side in 0..2 {
            let st = pb_op2(
                backend::sift_range::op_sift_call,
                5,
                list_nth(oi.args, side),
                list_nth(oi.args, 1 - side),
            )?;
            let lhs = st.p[0];
            let rhs = st.p[1];
            if lhs.is_null() || rhs.is_null() || node_tag(rhs) != TAG_CONST {
                continue;
            }
            let ci = query::const_info(rhs);
            if ci.is_null != 0 {
                continue;
            }
            if attno > 0 {
                if node_tag(lhs) != TAG_VAR {
                    continue;
                }
                let vi = query::var_info(lhs);
                if vi.varno as u32 != scanrelid || vi.attno as i16 != attno || vi.levelsup != 0 {
                    continue;
                }
            } else {
                if ix_expr.is_null() {
                    continue;
                }
                let sx = pb_op1(backend::sift_range::op_sift_call, 5, ix_expr.cast_mut())?;
                if !pg_equal(lhs, sx.p[0])? {
                    continue;
                }
            }
            let opno = if side == 0 {
                oi.op_or_result_type as u32
            } else {
                pg_cat_oid(14, oi.op_or_result_type, 0, 0, 0)? as u32 // get_commutator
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
                oi.collation as u32,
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
                backend::jstar_fuse::op_jstar(&mut sk)?;
            }
            return Ok(true);
        }
    }
    Ok(false)
}

pub(super) fn series_column(a: &mut SiftPbLeafArgs, sub: u64) -> Result<(), SiftError> {
    set_u(
        a,
        pb_op3(backend::jstar_fuse::op_jstar, sub, a.p[0], a.p[1], a.p[2]).map(|r| r.u[0]),
    )
}
pub(super) fn join_fact_probe_quals(a: &mut SiftPbLeafArgs, sub: u64) -> Result<(), SiftError> {
    let ja = pb_op3(backend::jstar_fuse::op_jstar, sub, a.p[0], a.p[1], a.p[2])?;
    a.p[0] = ja.p[0];
    a.u[0] = ja.u[0];
    Ok(())
}

unsafe extern "C" fn pb_lazy_resolve_eq_cb(ctx: *mut c_void, ic: c_int, key_typid: u32) -> u32 {
    use crate::plan::host::client::{arr_rw, fd_get};
    use crate::plan::host::fields::descriptors::{
        FD_RELATIONDATA_RD_OPCINTYPE, FD_RELATIONDATA_RD_OPFAMILY,
    };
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
    let ty = u64::from(key_typid);
    let Ok(mut eq) = pg_leaf::family_member(opf, opc, ty, 3) else {
        return 0;
    };
    if eq == 0 {
        let Ok(fallback) = pg_leaf::family_member(opf, ty, ty, 3) else {
            return 0;
        };
        eq = fallback;
    }
    if eq == 0 {
        return 0;
    }
    pg_leaf::operator_info(eq).map_or(0, |operator| operator.function as u32)
}

pub(super) fn export_star_scan_keys(
    r: *mut c_void,
    ix: *mut c_void,
    ks: *mut c_void,
    n: *mut c_void,
    im: u32,
    nk: c_int,
) -> Result<*mut c_void, SiftError> {
    let sk = pb_op_run(
        backend::jstar_fuse::op_jstar,
        SiftPbLeafArgs::default()
            .with_u(&[3, u64::from(im)])
            .with_p(&[r, ix, ks, n])
            .with_i(&[i64::from(nk)]),
    )?;
    Ok(sk.p[0])
}

pub(super) fn export_series_seed(
    p: *mut c_void,
    l: *mut c_void,
    fn_: *mut c_void,
    lf: bool,
) -> Result<u64, SiftError> {
    let ss = pb_op_run(
        backend::jstar_fuse::op_jstar,
        SiftPbLeafArgs::default()
            .with_u(&[4, u64::from(lf)])
            .with_p(&[p, l, fn_]),
    )?;
    Ok(ss.u[0])
}

pub(super) fn export_star_lazy_resolve_ios(
    ps: *mut c_void,
    v: *mut c_void,
) -> Result<*mut c_void, SiftError> {
    let ra = pb_op2(backend::jstar_fuse::op_jstar, 20, ps, v)?;
    Ok(ra.p[0])
}

pub(super) fn export_star_lazy_match_keys(
    ix: *mut c_void,
    ka: *mut c_void,
    kt: *mut c_void,
    kc: *mut c_void,
    ic: *mut c_void,
    ep: *mut c_void,
    of: c_int,
    nk: c_int,
) -> Result<u64, SiftError> {
    let ma = pb_op1(backend::jstar_fuse::op_jstar, 21, ix)?;
    // SAFETY: caller pointers are valid for `nkeys` elements.
    let ok = unsafe {
        sift_rs_star_lazy_match_index_keys_at(
            ma.i[0] as c_int,
            of,
            nk,
            ma.p[0].cast(),
            ma.p[1].cast(),
            ka.cast(),
            kt.cast(),
            kc.cast(),
            ic.cast(),
            ep.cast(),
            Some(pb_lazy_resolve_eq_cb),
            ix,
        )
    };
    Ok(u64::from(ok))
}

pub(super) fn export_star_lazy_set_index(
    lz: *mut c_void,
    ix: *mut c_void,
    ic: *mut c_void,
    ep: *mut c_void,
    cs: *mut c_void,
    nc: c_int,
    dr: c_int,
) -> Result<(), SiftError> {
    let mut sa = SiftPbLeafArgs::default();
    sa.u[0] = 23;
    sa.p[0] = lz;
    sa.p[1] = ix;
    sa.p[2] = ic;
    sa.p[3] = ep;
    sa.p[4] = cs;
    sa.i[0] = i64::from(nc);
    sa.i[1] = i64::from(dr);
    backend::jstar_fuse::op_jstar(&mut sa)
}
