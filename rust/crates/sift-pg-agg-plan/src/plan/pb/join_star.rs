use super::backend;
use super::backend::query;
use super::{pg_copy_object, pg_equal, pg_expr_mut};
use crate::hooks::{
    SiftRsStarLazyMatchIndexKeysAtArgs, sift_rs_star_lazy_const_op_ok, sift_rs_star_lazy_match_index_keys_at,
};
use crate::plan::abi::star::{
    CSiftStarPush, CSiftStarRange, SSC_STR, SSP_EXACT, SSP_NONE, SSP_RANGE, SSP_RANGE_LIST, star_period,
};
use crate::plan::consts::{BT_EQUAL_STRAT_INT as BT_EQUAL_STRAT, SSC_INT};
use crate::plan::host::client::fd_ptr;
use crate::plan::host::pg;
use crate::plan::pb::core::plan_fact_ok_rs;
use crate::plan::star::push::star_push;
use core::ffi::c_int;
use core::ptr;
use sift_abi::PgNode;
use sift_abi::pg::{DATEOID, INT2OID, INT4OID, INT8OID, TIMESTAMPOID, TIMESTAMPTZOID};
use sift_host::SiftError;
use sift_pg_agg_abi::agg::CSiftAggXDim;
use sift_pg_agg_abi::plan_star::CSiftStarDim;
use sift_pg_base::pg::borrow::{PgListRef, PgRef, PgSet};
use sift_pg_base::pg::nodes::OperatorKind;
use sift_pg_base::pg::{McxtOps, McxtRef};
use sift_pg_sys::pg as sys;
use sift_planner::{
    semi_rel_too_small, series_cost_exact as series_cost, star_write_int_keys, truth_apply_op, truth_passes_mask,
};

type NodeOpt<'a> = Option<PgRef<'a, PgNode>>;
type RootOpt<'a> = Option<PgRef<'a, sys::PlannerInfo>>;

fn ptr_of<T>(r: Option<PgRef<'_, T>>) -> *mut T {
    r.map_or(ptr::null_mut(), PgRef::as_ptr)
}

const F_GEN_SERIES_I4_2: u64 = 1067;
const F_GEN_SERIES_I4_3: u64 = 1066;
const F_GEN_SERIES_I8_2: u64 = 1069;
const F_GEN_SERIES_I8_3: u64 = 1068;

pub fn sift_agg_series_cost(pairs: f64) -> f64 {
    let gc = query::guc_costs();
    series_cost(pairs, gc.operator_cost)
}
fn push_type(xd: &CSiftAggXDim, d: &CSiftStarDim, k: usize) -> Result<Option<u32>, SiftError> {
    let typid = xd.ftype[k];
    let ktype =
        if star_period(xd.mode) { pg::type_cache(xd.ktype[k] as u64, 0x800)?.element_type as u32 } else { xd.ktype[k] };
    let pushable = match d.shape.kcls[k] {
        SSC_INT => int_key_type(typid),
        SSC_STR => backend::jstar_fuse::native_type(typid)?,
        _ => false,
    };
    Ok((ktype != 0 && (typid == ktype || (plain_int_type(typid) && plain_int_type(ktype))) && pushable)
        .then_some(typid))
}

fn fit_bounds(push: &mut CSiftStarPush, ranges: &mut [CSiftStarRange], tlo: i64, thi: i64) {
    if push.kind != SSP_RANGE_LIST {
        push.lo = push.lo.max(tlo);
        push.hi = push.hi.min(thi);
        push.empty |= push.kind != SSP_NONE && push.lo > push.hi;
        return;
    }
    let mut n = 0;
    for i in 0..ranges.len() {
        let lo = ranges[i].lo.max(tlo);
        let hi = ranges[i].hi.min(thi);
        if lo <= hi {
            ranges[n] = CSiftStarRange { lo, hi };
            n += 1;
        }
    }
    push.nranges = n as i32;
    push.empty |= n == 0;
    if n == 1 {
        push.kind = SSP_RANGE;
    }
    push.lo = if n > 0 { ranges[0].lo } else { 1 };
    push.hi = if n > 0 { ranges[n - 1].hi } else { 0 };
}

fn fit_integer_push(
    cx: McxtRef<'_>,
    push: &mut CSiftStarPush,
    typid: u32,
    keys: impl ExactSizeIterator<Item = i64>,
    ranges: &mut [CSiftStarRange],
) -> Result<(), SiftError> {
    let (tlo, thi) = match typid {
        INT2OID => (i16::MIN as i64, i16::MAX as i64),
        INT4OID | DATEOID => (i32::MIN as i64, i32::MAX as i64),
        _ => (i64::MIN, i64::MAX),
    };
    let mut fitted = vec![0i64; keys.len().max(1)];
    push.nkeys = star_write_int_keys(keys, tlo, thi, &mut fitted) as u32;
    push.keys = cx.copy_slice(&fitted)?.leak().as_ptr();
    fit_bounds(push, ranges, tlo, thi);
    Ok(())
}

pub(super) fn write_star_push(
    xd: &CSiftAggXDim,
    d: &CSiftStarDim,
    k: i32,
    raw_push: Option<&CSiftStarPush>,
    out: &mut CSiftStarPush,
) -> Result<bool, SiftError> {
    unsafe {
        let ku = k as usize;
        let Some(typid) = push_type(xd, d, ku)? else {
            return Ok(false);
        };
        let is_int = d.shape.kcls[ku] == SSC_INT;
        let mut push = match raw_push {
            Some(&push) => push,
            None => star_push(d, k)?,
        };
        if is_int {
            let cx = McxtRef::from_raw(ptr::null_mut());
            let nk = push.nkeys as usize;
            let ranges = if push.kind == SSP_RANGE_LIST {
                crate::guard::opt_slice_mut(push.ranges, push.nranges.max(0) as usize)
            } else {
                &mut []
            };
            if nk == 0 || !push.keys.is_null() {
                let keys = crate::guard::opt_slice(push.keys, nk);
                fit_integer_push(cx, &mut push, typid, keys.iter().copied(), ranges)?;
            } else {
                let rows = crate::guard::opt_slice(push.rows, nk);
                let col = crate::guard::opt_slice(d.col[ku], d.nrows as usize);
                let keys = rows.iter().map(|&r| col[r as usize] as i64);
                fit_integer_push(cx, &mut push, typid, keys, ranges)?;
            }
        }
        if push.empty {
            push = CSiftStarPush {
                kind: if is_int { SSP_RANGE } else { SSP_EXACT },
                lo: i64::from(is_int),
                empty: true,
                ..Default::default()
            };
        }
        *out = push;
        Ok(push.kind != SSP_NONE)
    }
}
fn series_bound_ok(
    root: PgRef<'_, sys::PlannerInfo>,
    fact_relids: PgSet<'_>,
    e: Option<PgRef<'_, sys::Node>>,
) -> Result<bool, SiftError> {
    let ep = ptr_of(e).cast::<PgNode>();
    let ex = backend::run::vars_within(root.as_ptr().cast(), ep, fact_relids.as_ptr().cast())?;
    if !ex {
        return Ok(false);
    }
    Ok(!(pg::ast_volatile(ep)? != 0) && !(pg::ast_returns_set(ep)? != 0) && !(pg::ast_subplans(ep)? != 0))
}
fn series_step_of(fn_expr: PgRef<'_, sys::FuncExpr>) -> Option<i64> {
    let args = fn_expr.args();
    if args.len() != 3 {
        return Some(1);
    }
    let c = args.get(2)?.cast::<sys::Const>()?;
    if c.constisnull() {
        return None;
    }
    let ci = query::const_info(c.as_ptr().cast());
    (ci.integer != 0).then_some(ci.integer)
}
pub(super) fn series_rte_rs<'a>(
    root: Option<PgRef<'a, sys::PlannerInfo>>,
    fact: Option<PgRef<'a, sys::RelOptInfo>>,
    rel: Option<PgRef<'a, sys::RelOptInfo>>,
) -> Result<Option<PgRef<'a, sys::FuncExpr>>, SiftError> {
    let (Some(root), Some(fact), Some(rel)) = (root, fact, rel) else {
        return Ok(None);
    };
    let Some(rte) = root.rte(rel.relid()) else {
        return Ok(None);
    };
    if rel.reloptkind() != sys::RelOptKind::RELOPT_BASEREL
        || rte.rtekind() != sys::RTEKind::RTE_FUNCTION
        || rte.funcordinality()
        || rte.functions().len() != 1
    {
        return Ok(None);
    }
    let fact_relids = fact.relids();
    if !crate::plan::host::client::bitmap(rel.lateral_relids().as_ptr().cast())
        .equals(crate::plan::host::client::bitmap(fact_relids.as_ptr().cast()))
    {
        return Ok(None);
    }
    let Some(f) = rte
        .functions()
        .get(0)
        .and_then(PgRef::cast::<sys::RangeTblFunction>)
        .and_then(|rtfunc| rtfunc.funcexpr())
        .and_then(PgRef::cast::<sys::FuncExpr>)
    else {
        return Ok(None);
    };
    if !matches!(u64::from(f.funcid()), F_GEN_SERIES_I4_2 | F_GEN_SERIES_I4_3 | F_GEN_SERIES_I8_2 | F_GEN_SERIES_I8_3) {
        return Ok(None);
    }
    let args = f.args();
    if !series_bound_ok(root, fact_relids, args.get(0))?
        || !series_bound_ok(root, fact_relids, args.get(1))?
        || series_step_of(f).is_none()
    {
        return Ok(None);
    }
    Ok(Some(f))
}
pub(super) fn semi_paths_rs(
    root: Option<PgRef<'_, sys::PlannerInfo>>,
    joinrel: Option<PgRef<'_, sys::RelOptInfo>>,
    outerrel: Option<PgRef<'_, sys::RelOptInfo>>,
    innerrel: Option<PgRef<'_, sys::RelOptInfo>>,
    jointype: u64,
    extra: NodeOpt<'_>,
) -> Result<(), SiftError> {
    let (Some(root), Some(joinrel), Some(outerrel), Some(innerrel)) = (root, joinrel, outerrel, innerrel) else {
        return Ok(());
    };
    let (jui, juo) =
        (sift_pg_sys::pg_layout().join_unique_inner as u64, sift_pg_sys::pg_layout().join_unique_outer as u64);
    if jointype != jui && jointype != juo {
        return Ok(());
    }
    let gf = query::guc_flags();
    if (gf.flags & 1) == 0 || (gf.flags & 2) != 0 {
        return Ok(());
    }
    let force = (gf.flags & (1 << 4)) != 0;
    let Some(parse) = root.parse() else {
        return Ok(());
    };
    if parse.command_type() != sys::CmdType::CMD_SELECT || !root.row_marks().is_empty() {
        return Ok(());
    }
    let other = if jointype == jui { outerrel } else { innerrel };
    let Some(rel) = backend::jstar_fuse::join_inputs(root, other, extra)? else {
        return Ok(());
    };
    if !plan_fact_ok_rs(root.as_ptr().cast(), rel.as_ptr().cast())? {
        return Ok(());
    }
    if semi_rel_too_small(force, f64::from(rel.pages()), rel.tuples()) {
        return Ok(());
    }
    backend::jstar_fuse::semi_join(root, joinrel, other, rel, extra, jointype)
}
pub(super) use super::join_safety::join_rel_raises_impl as join_rel_raises_rs;
pub(super) fn join_eclasses_raise_typed(root: RootOpt<'_>, rels: PgSet<'_>) -> Result<bool, SiftError> {
    backend::jstar_fuse::equivalences(root, rels)
}
pub fn join_eclasses_raise_rs(
    root: *mut sift_abi::HostPlannerInfo,
    rels: *mut sift_abi::PgBitmapset,
) -> Result<bool, SiftError> {
    // SAFETY: `root` and `rels` are live planner objects.
    unsafe { join_eclasses_raise_typed(PgRef::from_raw(root.cast()), PgSet::from_raw(rels.cast())) }
}
pub(crate) fn join_dim_quals_raise_rs(
    root: *mut sift_abi::HostPlannerInfo,
    rels: *mut sift_abi::PgBitmapset,
) -> Result<bool, SiftError> {
    // SAFETY: `root` and `rels` are live planner objects.
    let (Some(root_r), rels_s) =
        (unsafe { PgRef::<sys::PlannerInfo>::from_raw(root.cast()) }, unsafe { PgSet::from_raw(rels.cast()) })
    else {
        return Ok(false);
    };
    if join_eclasses_raise_typed(Some(root_r), rels_s)? {
        return Ok(true);
    }
    for r in rels_s.iter() {
        if let Some(pr) = root_r.rel(r)
            && join_rel_raises_rs(root, pr.as_ptr().cast(), rels)?
        {
            return Ok(true);
        }
    }
    Ok(false)
}
pub(super) fn join_path_always_read_first_rs(
    root: RootOpt<'_>,
    p: Option<PgRef<'_, sys::Path>>,
    dim_rels: PgSet<'_>,
    need_block: bool,
) -> Result<bool, SiftError> {
    let Some(p) = p else {
        return Ok(false);
    };
    if p.param_info().is_some() {
        return Ok(false);
    }
    match backend::jstar_fuse::join_inputs::blocking_path(root, p, dim_rels, need_block)? {
        backend::jstar_fuse::join_inputs::BlockingStep::No => Ok(false),
        backend::jstar_fuse::join_inputs::BlockingStep::Yes => Ok(true),
        backend::jstar_fuse::join_inputs::BlockingStep::Recurse(next, blk) => {
            join_path_always_read_first_rs(root, next, dim_rels, blk)
        }
    }
}
pub(super) fn join_dim_always_read_rs(
    root: RootOpt<'_>,
    out_rel: NodeOpt<'_>,
    dim_rels: PgSet<'_>,
) -> Result<bool, SiftError> {
    if dim_rels.iter().next().is_none() || dim_rels.iter().nth(1).is_some() {
        return Ok(false);
    }
    let (paths, need_block) = backend::jstar_fuse::join_inputs::owned_paths(root, out_rel)?;
    if paths.is_empty() {
        return Ok(false);
    }
    for item in paths.of::<sys::Path>() {
        if !join_path_always_read_first_rs(root, Some(item), dim_rels, need_block)? {
            return Ok(false);
        }
    }
    Ok(true)
}
fn truth_under<'a>(n: NodeOpt<'a>, v: &mut [u8; 3]) -> Result<NodeOpt<'a>, SiftError> {
    let (inner, present, type_id) = backend::jstar_fuse::join_inputs::coercion(n);
    if inner.is_none() {
        *v = [0, 1, 2];
        return Ok(n);
    }
    let c = truth_under(inner, v)?;
    truth_apply_op(!present, type_id, v);
    Ok(c)
}
pub(super) fn tests_contains_quals_rs<'a>(
    p: NodeOpt<'a>,
    clause: NodeOpt<'a>,
    rest_out: &mut NodeOpt<'a>,
) -> Result<NodeOpt<'a>, SiftError> {
    let mut tv = [0u8; 3];
    let c = truth_under(clause, &mut tv)?;
    let passes = truth_passes_mask(tv);
    backend::jstar_fuse::join_inputs::join_passes(p, c, rest_out, passes)
}
pub(super) fn star_lazy_rewrite_ios_mut<'a>(
    node: Option<PgRef<'a, sys::Node>>,
    ctx: NodeOpt<'a>,
) -> Result<NodeOpt<'a>, SiftError> {
    let Some(node) = node else {
        return Ok(None);
    };
    if let Some(v) = node.cast::<sys::Var>()
        && v.varno() as u32 == (-3i32) as u32
    {
        let ex = pg::ast_tle_by_resno(ptr_of(ctx), i64::from(v.varattno()));
        let copied = if !ex.is_null() {
            let ti = query::tail::tle_info(ex);
            pg_copy_object(ti.expr)?
        } else {
            pg_copy_object(node.as_ptr().cast())?
        };
        return Ok(unsafe { PgRef::from_raw(copied) });
    }
    let out = pg_expr_mut(node.as_ptr().cast(), &mut |child| {
        Ok(ptr_of(star_lazy_rewrite_ios_mut(unsafe { PgRef::from_raw(child.cast()) }, ctx)?))
    })?;
    Ok(unsafe { PgRef::from_raw(out) })
}
pub(super) fn star_lazy_match_const_col_rs(
    ix: NodeOpt<'_>,
    col: i32,
    ix_expr: NodeOpt<'_>,
    scanrelid: u32,
    static_quals: PgListRef<'_, sys::Node>,
    skey_out: Option<PgRef<'_, sys::ScanKeyData>>,
) -> Result<bool, SiftError> {
    let (attno, opfamily, indcoll) = backend::jstar_fuse::join_inputs::index_column(ix, col)?;
    for q in static_quals.iter().flatten() {
        let Some((OperatorKind::Call, oi)) = q.operator() else {
            continue;
        };
        let args = oi.args();
        if args.len() != 2 {
            continue;
        }
        let (left, right) = (ptr_of(args.get(0)).cast(), ptr_of(args.get(1)).cast());
        for (side, (a, b)) in [(left, right), (right, left)].into_iter().enumerate() {
            let st = backend::sift_range::strip_operands(a, b)?;
            let (Some(lhs), Some(rhs)) = (
                unsafe { PgRef::<sys::Node>::from_raw(st.left.cast()) },
                unsafe { PgRef::<sys::Node>::from_raw(st.right.cast()) }.and_then(PgRef::cast::<sys::Const>),
            ) else {
                continue;
            };
            if rhs.constisnull() {
                continue;
            }
            if attno > 0 {
                let Some(v) = lhs.cast::<sys::Var>() else {
                    continue;
                };
                if v.varno() as u32 != scanrelid || v.varattno() != attno || v.varlevelsup() != 0 {
                    continue;
                }
            } else {
                let Some(ix_expr) = ix_expr else {
                    continue;
                };
                let sx = backend::sift_range::strip_operands(ix_expr.as_ptr(), ptr::null_mut())?;
                if !pg_equal(lhs.as_ptr().cast(), sx.left)? {
                    continue;
                }
            }
            let opno = if side == 0 { oi.opno() } else { pg::operator_info(u64::from(oi.opno()))?.commutator as u32 };
            let strat = if opno != 0 { pg::operator_strategy(u64::from(opno), u64::from(opfamily))? as i32 } else { 0 };
            let proc = if opno != 0 { pg::operator_info(u64::from(opno))?.function as u32 } else { 0 };
            if !sift_rs_star_lazy_const_op_ok(opno, strat, BT_EQUAL_STRAT, indcoll, oi.inputcollid(), proc) {
                continue;
            }
            if let Some(skey) = skey_out {
                backend::jstar_fuse::join_inputs::scan_key(
                    skey,
                    rhs,
                    (col + 1) as i64,
                    u64::from(proc),
                    u64::from(indcoll),
                )?;
            }
            return Ok(true);
        }
    }
    Ok(false)
}
unsafe fn pb_lazy_resolve_eq_cb(ctx: *mut core::ffi::c_void, ic: c_int, key_typid: u32) -> u32 {
    use crate::plan::host::client::arr_rw;
    use crate::plan::host::fields::descriptors::{FD_RELATIONDATA_RD_OPCINTYPE, FD_RELATIONDATA_RD_OPFAMILY};
    let opf = arr_rw(fd_ptr(ctx.cast(), FD_RELATIONDATA_RD_OPFAMILY), 4, ic as u64, false, 0);
    let opc = arr_rw(fd_ptr(ctx.cast(), FD_RELATIONDATA_RD_OPCINTYPE), 4, ic as u64, false, 0);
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
pub(super) fn export_star_lazy_match_keys(
    ix: NodeOpt<'_>,
    ka: NodeOpt<'_>,
    kt: NodeOpt<'_>,
    kc: NodeOpt<'_>,
    ic: NodeOpt<'_>,
    ep: NodeOpt<'_>,
    of: c_int,
    nk: c_int,
) -> Result<bool, SiftError> {
    let (indnkeyatts, indkey, indcollation) = backend::jstar_fuse::join_inputs::index_metadata(ix)?;
    let ok = unsafe {
        sift_rs_star_lazy_match_index_keys_at(SiftRsStarLazyMatchIndexKeysAtArgs {
            indnkeyatts,
            offset: of,
            nkeys: nk,
            indkey: ptr_of(indkey).cast(),
            indcollation: ptr_of(indcollation).cast(),
            key_attnum: ptr_of(ka).cast(),
            key_typid: ptr_of(kt).cast(),
            key_coll: ptr_of(kc).cast(),
            idx_col_out: ptr_of(ic).cast(),
            eq_proc_out: ptr_of(ep).cast(),
            resolve_eq_cb: Some(pb_lazy_resolve_eq_cb),
            cb_ctx: ptr_of(ix).cast(),
        })
    };
    Ok(ok)
}
fn int_key_type(t: u32) -> bool {
    matches!(t, INT2OID | INT4OID | INT8OID | DATEOID | TIMESTAMPOID | TIMESTAMPTZOID)
}
fn plain_int_type(t: u32) -> bool {
    matches!(t, INT2OID | INT4OID | INT8OID)
}
