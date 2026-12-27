//! Replaces `src/host_pg/plan_bridge_join_star.c`:
//! star-join fact scan keys, lateral `generate_series` planning, semi-join
//! distinct right-side paths, dimension raise-order proofs, unnest containment
//! flag rewriting, and lazy star-dimension index matching.

use super::backend;
use super::backend::query;
use crate::plan::host::pg_leaf;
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
    bms_membership, bms_next_member, list_len, list_nth, node_tag, pg_copy_object, pg_equal,
    pg_expr_mut,
};
use crate::plan::consts::{TAG_CONST, TAG_FUNCEXPR, TAG_OPEXPR, TAG_VAR};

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
    // SAFETY: pointer, alignment, and lifetime invariants are upheld by the surrounding bounds checks.
    unsafe {
        let (xd, d) = (&*xd_p.cast::<CSiftAggXDim>(), &*d_p.cast::<CSiftStarDim>());
        let ku = k as usize;
        let typid = xd.ftype[ku];
        let is_period = matches!(xd.mode, 5 | 8 | 9 | 10 | 12); // sift_star_period
        let ktype = if is_period {
            pg_leaf::type_cache(xd.ktype[ku] as u64, 0x800)?.element_type as u32 // get_range_subtype
        } else {
            xd.ktype[ku]
        };
        let is_int = d.shape.kcls[ku] == SSC_INT;
        let pushable = if is_int {
            int_key_type(typid)
        } else if d.shape.kcls[ku] == SSC_STR {
            let mut na = backend::jstar_fuse::NativeType::default();

            na.type_id = typid as u64;
            na.execute()?;
            na.supported != 0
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
            sift_star_push(d_p.cast(), k)
        } else {
            *raw_push.cast::<CSiftStarPush>()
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
                slice::from_raw_parts(push.keys, nk)
            } else {
                let rows = slice::from_raw_parts(push.rows, nk);
                let col = d.col[ku];
                tmp_vec = rows.iter().map(|&r| *col.add(r as usize) as i64).collect();
                &tmp_vec
            };
            let dst_slice = slice::from_raw_parts_mut(dst_keys, nk.max(1));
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
                for &r in sift_pg_base::guard::opt_slice(push.ranges, nr_in) {
                    rlos.push(r.lo);
                    rhis.push(r.hi);
                }
                let nr = star_fit_int_ranges(&mut rlos, &mut rhis, tlo, thi);
                for i in 0..nr {
                    *push.ranges.add(i) = CSiftStarRange {
                        lo: rlos[i],
                        hi: rhis[i],
                    };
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
        let out = &mut *out_p.cast::<CSiftStarPush>();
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
}

// ============================================================================
// 2. Lateral generate_series & Semi-Join Paths
// ============================================================================

fn series_bound_ok(
    root: *mut sift_abi::HostPlannerInfo,
    fact_relids: *const sift_abi::PgBitmapset,
    e: *const c_void,
) -> Result<bool, SiftError> {
    let ex = backend::core_ops::vars_within(root.cast(), e.cast_mut(), fact_relids.cast_mut())?;
    if !ex {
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
    root: *mut sift_abi::HostPlannerInfo,
    fact: *const sift_abi::HostRelOptInfo,
    rel: *const sift_abi::HostRelOptInfo,
    fn_out: *mut *const c_void,
) -> Result<bool, SiftError> {
    let fri = query::rel_info(fact.cast_mut().cast());
    let ri = query::rel_info(rel.cast_mut().cast());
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
    root: *mut sift_abi::HostPlannerInfo,
    joinrel: *mut sift_abi::HostRelOptInfo,
    outerrel: *mut sift_abi::HostRelOptInfo,
    innerrel: *mut sift_abi::HostRelOptInfo,
    jointype: u64,
    extra: *mut c_void,
) -> Result<(), SiftError> {
    let (jui, juo) = (
        sift_pg_sys::pg_layout().join_unique_inner as u64,
        sift_pg_sys::pg_layout().join_unique_outer as u64,
    );
    if jointype != jui && jointype != juo {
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
    let other = if jointype == jui { outerrel } else { innerrel };
    let mut chk = backend::jstar_fuse::JoinInputs {
        root: root.cast(),
        other,
        extra,
        ..Default::default()
    };
    chk.execute()?;
    if chk.flags == 0 {
        return Ok(());
    }
    let rel = chk.root;
    if !plan_fact_ok_rs(root, rel.cast())? {
        return Ok(());
    }
    let ri = query::rel_info(rel);
    if semi_rel_too_small(force, ri.pages as f64, ri.tuples) {
        return Ok(());
    }
    let mut em = backend::jstar_fuse::SemiJoin {
        root: root.cast(),
        join: joinrel.cast(),
        other: other.cast(),
        relation: rel,
        extra,
        join_type: jointype,
    };
    em.execute()
}

// ============================================================================
// 4. Dimension Raise-Order Proofs
// ============================================================================

pub(super) fn join_rel_raises_rs(
    root: *mut sift_abi::HostPlannerInfo,
    rel: *const sift_abi::HostRelOptInfo,
    rels: *mut sift_abi::PgBitmapset,
) -> Result<bool, SiftError> {
    super::join_safety::join_rel_raises_impl(root, rel, rels)
}

pub fn join_eclasses_raise_rs(
    root: *mut sift_abi::HostPlannerInfo,
    rels: *mut sift_abi::PgBitmapset,
) -> Result<bool, SiftError> {
    let mut a = backend::jstar_fuse::Equivalences {
        root: root.cast(),
        relation: rels,
        ..Default::default()
    };
    a.execute()?;
    Ok(a.found != 0)
}

pub(super) fn join_dim_quals_raise_rs(
    root: *mut sift_abi::HostPlannerInfo,
    rels: *mut sift_abi::PgBitmapset,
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
    root: *mut sift_abi::HostPlannerInfo,
    p: *mut c_void,
    dim_rels: *mut sift_abi::PgBitmapset,
    need_block: bool,
) -> Result<bool, SiftError> {
    if p.is_null() {
        return Ok(false);
    }
    let pi = query::tail::path_info(p);
    if !pi.params.is_null() {
        return Ok(false);
    }
    let mut ca = backend::jstar_fuse::join_inputs::BlockingPath::default();

    ca.root = root.cast();
    ca.path = p;
    ca.dimensions = dim_rels;
    ca.blocking = u64::from(need_block);
    ca.execute()?;
    match ca.kind {
        0 => Ok(false),
        1 => Ok(true),
        2 => join_path_always_read_first_rs(root, ca.root, dim_rels, ca.blocking != 0),
        _ => Ok(false),
    }
}

pub(super) fn join_dim_always_read_rs(
    root: *mut sift_abi::HostPlannerInfo,
    out_rel: *mut c_void,
    dim_rels: *mut sift_abi::PgBitmapset,
) -> Result<bool, SiftError> {
    if bms_membership(dim_rels) != BMS_SINGLETON {
        return Ok(false);
    }
    let mut ca = backend::jstar_fuse::join_inputs::OwnedPaths {
        root: root.cast(),
        paths: out_rel,
        ..Default::default()
    };
    ca.execute()?;
    let paths = ca.root;
    let need_block = ca.need_block != 0;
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
    let mut ta = backend::jstar_fuse::join_inputs::Coercion {
        node: n.cast_mut(),
        ..Default::default()
    };
    ta.execute()?;
    if ta.node.is_null() {
        *v = [0, 1, 2];
        return Ok(n);
    }
    let c = truth_under(ta.node, v)?;
    truth_apply_op(ta.present == 0, ta.type_id as u8, v);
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
    let mut qa = backend::jstar_fuse::join_inputs::JoinPasses::default();

    qa.plan = p;
    qa.clause = c.cast_mut();
    qa.rest = rest_out.cast();
    qa.passes = passes as u64;
    qa.execute()?;
    Ok(qa.plan)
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
            let ex = pg_leaf::ast_tle_by_resno(ctx, vi.attno);
            if !ex.is_null() {
                let ti = query::tail::tle_info(ex);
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
    let mut ii = backend::jstar_fuse::join_inputs::IndexColumn::default();

    ii.index = ix;
    ii.column = col as i64;
    ii.execute()?;
    let attno = ii.column as i16;
    let opfamily = ii.family as u32;
    let indcoll = ii.collation as u32;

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
            let st = backend::sift_range::strip_operands(
                list_nth(oi.args, side),
                list_nth(oi.args, 1 - side),
            )?;
            let lhs = st.left;
            let rhs = st.right;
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
                let sx =
                    backend::sift_range::strip_operands(ix_expr.cast_mut(), core::ptr::null_mut())?;
                if !pg_equal(lhs, sx.left)? {
                    continue;
                }
            }
            let opno = if side == 0 {
                oi.op_or_result_type as u32
            } else {
                pg_leaf::operator_info(oi.op_or_result_type)?.commutator as u32 // get_commutator
            };
            let strat = if opno != 0 {
                pg_leaf::operator_strategy(opno as u64, opfamily as u64)? as c_int
            } else {
                0
            };
            let proc = if opno != 0 {
                pg_leaf::operator_info(opno as u64)?.function as u32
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
                let mut sk = backend::jstar_fuse::join_inputs::ScanKey::default();

                sk.key = skey_out;
                sk.constant = rhs;
                sk.column = (col + 1) as i64;
                sk.procedure = proc as u64;
                sk.collation = indcoll as u64;
                sk.execute()?;
            }
            return Ok(true);
        }
    }
    Ok(false)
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
    let mut sk = backend::jstar_fuse::StarKeys {
        mode: u64::from(im),
        root: r,
        index: ix,
        keys: ks,
        node: n,
        count: i64::from(nk),
    };
    sk.execute()?;
    Ok(sk.root)
}

pub(super) fn export_series_seed(
    p: *mut c_void,
    l: *mut c_void,
    fn_: *mut c_void,
    lf: bool,
) -> Result<u64, SiftError> {
    let mut ss = backend::jstar_fuse::SeriesPlan {
        left: u64::from(lf),
        plan: p,
        relation: l,
        function: fn_,
        ..Default::default()
    };
    ss.execute()?;
    Ok(ss.accepted)
}

pub(super) fn export_star_lazy_resolve_ios(
    ps: *mut c_void,
    v: *mut c_void,
) -> Result<*mut c_void, SiftError> {
    let mut ra = backend::jstar_fuse::join_inputs::PlannedVar {
        state: ps,
        variable: v,
    };
    ra.execute()?;
    Ok(ra.state)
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
    let mut ma = backend::jstar_fuse::join_inputs::IndexMetadata {
        index: ix,
        ..Default::default()
    };
    ma.execute()?;
    // SAFETY: caller pointers are valid for `nkeys` elements.
    let ok = unsafe {
        sift_rs_star_lazy_match_index_keys_at(
            ma.count as c_int,
            of,
            nk,
            ma.index.cast(),
            ma.types.cast(),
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
    let mut sa = backend::jstar_fuse::join_inputs::LazyIndex::default();

    sa.lazy = lz;
    sa.index = ix;
    sa.clause = ic;
    sa.expression = ep;
    sa.context = cs;
    sa.column = i64::from(nc);
    sa.count = i64::from(dr);
    sa.execute()
}
