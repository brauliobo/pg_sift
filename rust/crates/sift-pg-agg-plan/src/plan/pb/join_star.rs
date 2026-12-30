use super::backend;
use super::backend::query;
use super::{
    bms_iter, bms_membership, list_first, list_len, list_nth, node_tag, pg_copy_object, pg_equal,
    pg_expr_mut,
};
use crate::hooks::{
    SiftRsStarLazyMatchIndexKeysAtArgs, sift_rs_star_lazy_const_op_ok,
    sift_rs_star_lazy_match_index_keys_at,
};
use crate::plan::abi::star::{
    CSiftStarPush, CSiftStarRange, SSC_STR, SSP_EXACT, SSP_NONE, SSP_RANGE, SSP_RANGE_LIST,
};
use crate::plan::consts::{BMS_SINGLETON, CMD_SELECT, RELOPT_BASEREL, RTE_FUNCTION};
use crate::plan::consts::{BT_EQUAL_STRAT_INT as BT_EQUAL_STRAT, SSC_INT};
use crate::plan::consts::{TAG_CONST, TAG_FUNCEXPR, TAG_OPEXPR, TAG_VAR};
use crate::plan::host::client::fd_ptr;
use crate::plan::host::pg;
use crate::plan::pb::core::plan_fact_ok_rs;
use crate::plan::star::push::sift_star_push;
use core::ffi::c_int;
use core::ptr;
use sift_abi::pg::{DATEOID, INT2OID, INT4OID, INT8OID, TIMESTAMPOID, TIMESTAMPTZOID};
use sift_host::SiftError;
use sift_pg_agg_abi::agg::CSiftAggXDim;
use sift_pg_agg_abi::plan_star::CSiftStarDim;
use sift_pg_base::pg::ast::list_iter_ptr;
use sift_planner::{
    semi_rel_too_small, series_cost_exact as series_cost, star_fit_int_keys, star_fit_int_ranges,
    truth_apply_op, truth_passes_mask,
};
const F_GEN_SERIES_I4_2: u64 = 1067;
const F_GEN_SERIES_I4_3: u64 = 1066;
const F_GEN_SERIES_I8_2: u64 = 1069;
const F_GEN_SERIES_I8_3: u64 = 1068;
pub extern "C" fn sift_agg_series_cost(pairs: f64) -> f64 {
    let gc = query::guc_costs();
    series_cost(pairs, gc.operator_cost)
}
pub(super) fn star_fit_push_rs(
    xd_p: *const sift_abi::PgNode,
    d_p: *const sift_abi::PgNode,
    k: i32,
    raw_push: *const sift_abi::PgNode,
    out_p: *mut sift_abi::PgNode,
) -> Result<bool, SiftError> {
    unsafe {
        let (xd, d) = (&*xd_p.cast::<CSiftAggXDim>(), &*d_p.cast::<CSiftStarDim>());
        let ku = k as usize;
        let typid = xd.ftype[ku];
        let is_period = matches!(xd.mode, 5 | 8 | 9 | 10 | 12); // sift_star_period
        let ktype = if is_period {
            pg::type_cache(xd.ktype[ku] as u64, 0x800)?.element_type as u32 // get_range_subtype
        } else {
            xd.ktype[ku]
        };
        let is_int = d.shape.kcls[ku] == SSC_INT;
        let pushable = if is_int {
            int_key_type(typid)
        } else if d.shape.kcls[ku] == SSC_STR {
            backend::jstar_fuse::native_type(typid)?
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
                pg::alloc((nk.max(1) * core::mem::size_of::<i64>()) as u64)?.cast::<i64>();
            let tmp_vec: Vec<i64>;
            let src_slice: &[i64] = if nk == 0 {
                &[]
            } else if !push.keys.is_null() {
                crate::guard::opt_slice(push.keys, nk)
            } else {
                let rows = crate::guard::opt_slice(push.rows, nk);
                let col = d.col[ku];
                tmp_vec = rows.iter().map(|&r| *col.add(r as usize) as i64).collect();
                &tmp_vec
            };
            let dst_slice = crate::guard::opt_slice_mut(dst_keys, nk.max(1));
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
                push.nranges = nr as i32;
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
fn series_bound_ok(
    root: *mut sift_abi::HostPlannerInfo,
    fact_relids: *const sift_abi::PgBitmapset,
    e: *const sift_abi::PgNode,
) -> Result<bool, SiftError> {
    let ex = backend::run::vars_within(root.cast(), e.cast_mut(), fact_relids.cast_mut())?;
    if !ex {
        return Ok(false);
    }
    Ok(
        !(pg::ast_volatile(e.cast_mut())? != 0) // !contain_volatile_functions
        && !(pg::ast_returns_set(e.cast_mut())? != 0) // !expression_returns_set
        && !(pg::ast_subplans(e.cast_mut())? != 0),
    ) // !contain_subplans
}
fn series_step_of(fn_expr: *const sift_abi::PgNode) -> Option<i64> {
    let fi = query::tail::op_func_info(fn_expr);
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
    fn_out: *mut *const sift_abi::PgNode,
) -> Result<bool, SiftError> {
    let fri = query::rel_info(fact.cast());
    let ri = query::rel_info(rel.cast());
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
    let mi = query::node_fields::range_function(list_first(rti.functions));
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
    if !series_bound_ok(root, fri.relids, list_first(fi.args))?
        || !series_bound_ok(root, fri.relids, list_nth(fi.args, 1))?
        || series_step_of(f).is_none()
    {
        return Ok(false);
    }
    unsafe { *fn_out = f };
    Ok(true)
}
pub(super) fn semi_paths_rs(
    root: *mut sift_abi::HostPlannerInfo,
    joinrel: *mut sift_abi::HostRelOptInfo,
    outerrel: *mut sift_abi::HostRelOptInfo,
    innerrel: *mut sift_abi::HostRelOptInfo,
    jointype: u64,
    extra: *mut sift_abi::PgNode,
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
    let Some(rel) = backend::jstar_fuse::join_inputs(root.cast(), other, extra)? else {
        return Ok(());
    };
    if !plan_fact_ok_rs(root, rel.cast())? {
        return Ok(());
    }
    let ri = query::rel_info(rel);
    if semi_rel_too_small(force, ri.pages as f64, ri.tuples) {
        return Ok(());
    }
    backend::jstar_fuse::semi_join(
        root.cast(),
        joinrel.cast(),
        other.cast(),
        rel,
        extra,
        jointype,
    )
}
pub(super) use super::join_safety::join_rel_raises_impl as join_rel_raises_rs;
pub fn join_eclasses_raise_rs(
    root: *mut sift_abi::HostPlannerInfo,
    rels: *mut sift_abi::PgBitmapset,
) -> Result<bool, SiftError> {
    backend::jstar_fuse::equivalences(root.cast(), rels)
}
pub(crate) fn join_dim_quals_raise_rs(
    root: *mut sift_abi::HostPlannerInfo,
    rels: *mut sift_abi::PgBitmapset,
) -> Result<bool, SiftError> {
    if join_eclasses_raise_rs(root, rels)? {
        return Ok(true);
    }
    for r in unsafe { bms_iter(rels.cast()) } {
        let pr = query::planner_rel(root, r as i64);
        if !pr.is_null() && join_rel_raises_rs(root, pr, rels)? {
            return Ok(true);
        }
    }
    Ok(false)
}
pub(super) fn join_path_always_read_first_rs(
    root: *mut sift_abi::HostPlannerInfo,
    p: *mut sift_abi::PgNode,
    dim_rels: *mut sift_abi::PgBitmapset,
    need_block: bool,
) -> Result<bool, SiftError> {
    if p.is_null() {
        return Ok(false);
    }
    let pi = query::tail::path_info(p.cast_const());
    if !pi.params.is_null() {
        return Ok(false);
    }
    match backend::jstar_fuse::join_inputs::blocking_path(root.cast(), p, dim_rels, need_block)? {
        backend::jstar_fuse::join_inputs::BlockingStep::No => Ok(false),
        backend::jstar_fuse::join_inputs::BlockingStep::Yes => Ok(true),
        backend::jstar_fuse::join_inputs::BlockingStep::Recurse(next, blk) => {
            join_path_always_read_first_rs(root, next, dim_rels, blk)
        }
    }
}
pub(super) fn join_dim_always_read_rs(
    root: *mut sift_abi::HostPlannerInfo,
    out_rel: *mut sift_abi::PgNode,
    dim_rels: *mut sift_abi::PgBitmapset,
) -> Result<bool, SiftError> {
    if bms_membership(dim_rels) != BMS_SINGLETON {
        return Ok(false);
    }
    let (paths, need_block) = backend::jstar_fuse::join_inputs::owned_paths(root.cast(), out_rel)?;
    if paths.is_null() {
        return Ok(false);
    }
    for item in unsafe { list_iter_ptr::<sift_abi::PgNode>((paths).cast()) } {
        if !join_path_always_read_first_rs(root, item, dim_rels, need_block)? {
            return Ok(false);
        }
    }
    Ok(true)
}
fn truth_under(
    n: *const sift_abi::PgNode,
    v: &mut [u8; 3],
) -> Result<*const sift_abi::PgNode, SiftError> {
    let (inner, present, type_id) = backend::jstar_fuse::join_inputs::coercion(n.cast_mut());
    if inner.is_null() {
        *v = [0, 1, 2];
        return Ok(n);
    }
    let c = truth_under(inner, v)?;
    truth_apply_op(!present, type_id, v);
    Ok(c)
}
pub(super) fn tests_contains_quals_rs(
    p: *mut sift_abi::PgNode,
    clause: *const sift_abi::PgNode,
    rest_out: *mut *mut sift_abi::PgNode,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    let mut tv = [0u8; 3];
    let c = truth_under(clause, &mut tv)?;
    let passes = truth_passes_mask(tv);
    backend::jstar_fuse::join_inputs::join_passes(p, c.cast_mut(), rest_out, passes)
}
pub(super) fn star_lazy_rewrite_ios_mut(
    node: *mut sift_abi::PgNode,
    ctx: *mut sift_abi::PgNode,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    if node.is_null() {
        return Ok(ptr::null_mut());
    }
    if node_tag(node) == TAG_VAR {
        let vi = query::var_info(node);
        if vi.varno == u64::from((-3i32) as u32) {
            let ex = pg::ast_tle_by_resno(ctx, vi.attno);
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
    ix: *mut sift_abi::PgNode,
    col: i32,
    ix_expr: *const sift_abi::PgNode,
    scanrelid: u32,
    static_quals: *mut sift_abi::PgNode,
    skey_out: *mut sift_abi::PgNode,
) -> Result<bool, SiftError> {
    let (attno, opfamily, indcoll) = backend::jstar_fuse::join_inputs::index_column(ix, col)?;
    for q in unsafe { list_iter_ptr::<sift_abi::PgNode>((static_quals).cast()) } {
        if node_tag(q) != TAG_OPEXPR {
            continue;
        }
        let oi = query::tail::op_func_info(q);
        if list_len(oi.args) != 2 {
            continue;
        }
        let (left, right) = crate::plan::pb::list_pair(oi.args);
        for (side, (a, b)) in [(left, right), (right, left)].into_iter().enumerate() {
            let st = backend::sift_range::strip_operands(a, b)?;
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
                pg::operator_info(oi.op_or_result_type)?.commutator as u32 // get_commutator
            };
            let strat = if opno != 0 {
                pg::operator_strategy(opno as u64, opfamily as u64)? as i32
            } else {
                0
            };
            let proc = if opno != 0 {
                pg::operator_info(opno as u64)?.function as u32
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
                backend::jstar_fuse::join_inputs::scan_key(
                    skey_out,
                    rhs,
                    (col + 1) as i64,
                    proc as u64,
                    indcoll as u64,
                )?;
            }
            return Ok(true);
        }
    }
    Ok(false)
}
unsafe fn pb_lazy_resolve_eq_cb(ctx: *mut core::ffi::c_void, ic: c_int, key_typid: u32) -> u32 {
    use crate::plan::host::client::arr_rw;
    use crate::plan::host::fields::descriptors::{
        FD_RELATIONDATA_RD_OPCINTYPE, FD_RELATIONDATA_RD_OPFAMILY,
    };
    let opf = arr_rw(
        fd_ptr(ctx.cast(), FD_RELATIONDATA_RD_OPFAMILY),
        4,
        ic as u64,
        false,
        0,
    );
    let opc = arr_rw(
        fd_ptr(ctx.cast(), FD_RELATIONDATA_RD_OPCINTYPE),
        4,
        ic as u64,
        false,
        0,
    );
    let ty = u64::from(key_typid);
    let Ok(mut eq) = pg::family_member(opf, opc, ty, 3) else {
        return 0;
    };
    if eq == 0 {
        let Ok(fallback) = pg::family_member(opf, ty, ty, 3) else {
            return 0;
        };
        eq = fallback;
    }
    if eq == 0 {
        return 0;
    }
    pg::operator_info(eq).map_or(0, |operator| operator.function as u32)
}
pub(super) fn export_star_scan_keys(
    r: *mut sift_abi::PgNode,
    ix: *mut sift_abi::PgNode,
    ks: *mut sift_abi::PgNode,
    n: *mut sift_abi::PgNode,
    im: u32,
    nk: c_int,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    backend::jstar_fuse::star_keys(r, ix, ks, n, u64::from(im), i64::from(nk))
}
pub(super) fn export_series_seed(
    p: *mut sift_abi::PgNode,
    l: *mut sift_abi::PgNode,
    fn_: *mut sift_abi::PgNode,
    lf: bool,
) -> Result<u64, SiftError> {
    Ok(u64::from(backend::jstar_fuse::series_plan(p, l, fn_, lf)?))
}
pub(super) fn export_star_lazy_resolve_ios(
    ps: *mut sift_abi::PgNode,
    v: *mut sift_abi::PgNode,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    Ok(backend::jstar_fuse::join_inputs::planned_var(ps, v))
}
pub(super) fn export_star_lazy_match_keys(
    ix: *mut sift_abi::PgNode,
    ka: *mut sift_abi::PgNode,
    kt: *mut sift_abi::PgNode,
    kc: *mut sift_abi::PgNode,
    ic: *mut sift_abi::PgNode,
    ep: *mut sift_abi::PgNode,
    of: c_int,
    nk: c_int,
) -> Result<u64, SiftError> {
    let (indnkeyatts, indkey, indcollation) = backend::jstar_fuse::join_inputs::index_metadata(ix)?;
    let ok = unsafe {
        sift_rs_star_lazy_match_index_keys_at(SiftRsStarLazyMatchIndexKeysAtArgs {
            indnkeyatts,
            offset: of,
            nkeys: nk,
            indkey: indkey.cast(),
            indcollation: indcollation.cast(),
            key_attnum: ka.cast(),
            key_typid: kt.cast(),
            key_coll: kc.cast(),
            idx_col_out: ic.cast(),
            eq_proc_out: ep.cast(),
            resolve_eq_cb: Some(pb_lazy_resolve_eq_cb),
            cb_ctx: ix.cast(),
        })
    };
    Ok(u64::from(ok))
}
pub(super) fn export_star_lazy_set_index(
    lz: *mut sift_abi::PgNode,
    ix: *mut sift_abi::PgNode,
    ic: *mut sift_abi::PgNode,
    ep: *mut sift_abi::PgNode,
    cs: *mut sift_abi::PgNode,
    nc: c_int,
    dr: c_int,
) -> Result<(), SiftError> {
    backend::jstar_fuse::join_inputs::lazy_index(lz, ix, ic, ep, cs, nc, dr)
}
fn int_key_type(t: u32) -> bool {
    matches!(
        t,
        INT2OID | INT4OID | INT8OID | DATEOID | TIMESTAMPOID | TIMESTAMPTZOID
    )
}
fn plain_int_type(t: u32) -> bool {
    matches!(t, INT2OID | INT4OID | INT8OID)
}
