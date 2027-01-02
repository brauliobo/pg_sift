use super::backend::query;
use super::range::{range_join_clause_vars, range_join_dim_range_consts, range_join_list_vals, range_join_strip_var};
use super::{WalkCtrl, backend, list_len, opt_abi, pg_equal, sys_ref, walk_query_tree};
use crate::hooks::{
    scope_spec_extra_ints, scope_spec_ints, sift_rs_scope_spec_unpack_extra_body,
    sift_rs_scope_spec_unpack_extra_counts, sift_rs_scope_spec_unpack_prim_body, sift_rs_scope_spec_unpack_prim_hdr,
    sift_rs_win_parse_frame, sift_rs_win_prefix_func_ok, sift_rs_win_validate_rolling_frame,
};
use crate::pg::{NodeOpt, PlanRelOpt, PlanRootOpt, node_ptr, planner_node, planner_oids, required_node};
use crate::plan::abi::scope::CScopeSpec;
use crate::plan::abi::scope::{CScopeKeyGroup, CScopeLookupGroup, CScopeLookupJoin};
use crate::plan::consts::{
    PG_CATALOG_NAMESPACE, QTW_EXAMINE_RTES_BEFORE, RELKIND_PARTITIONED_TABLE, RTE_RELATION_WORD as RTE_RELATION,
};

use crate::plan::host::pg;
use crate::plan::join::pg::u64_p;
use crate::plan::scope::dim_compose::dimension_groups::CScopeTopkDim;
use crate::plan::scope::pg_leaf::PgOnlyHost;
use core::ffi::c_int;
use sift_abi::PgNode;
use sift_abi::agg::{SVEC_DATUM, SVEC_F64, SVEC_NUM64, SVEC_NUM128, SVEC_STRVIEW};
use sift_abi::pg::{DATEOID, FLOAT4OID, FLOAT8OID, INT4OID, INT8OID, NUMERICOID, TIMESTAMPOID, TIMESTAMPTZOID};
use sift_host::SiftError;
use sift_pg_agg_abi::acc::CSiftAggCall;
use sift_pg_agg_abi::agg::CSiftAggSpec;
use sift_pg_agg_abi::exec_unnest_leaf::CSiftAggWindowSpec;
use sift_pg_agg_abi::exec_window::CSiftWinVal;
use sift_pg_agg_exec::win::stream_abi;
use sift_pg_base::pg::borrow::{PgListRef, PgOidList, PgRef, PgRefOpt};
use sift_pg_base::pg::{McxtOps, McxtRef, build::PgListBuf};
use sift_pg_base::zero::FromZeros;
use sift_pg_core::sys::root::col::abi::PgInterval;
use sift_pg_sys::pg::{self as sys, NodeTag};
use sift_vec::scope_plan::rewrite_keyrels::{ScopeKeys, ScopeRewrite, run_scope_rewrite};
use std::collections::HashSet;
const USECS_PER_DAY_F: f64 = 86_400_000_000.0;
const FRAMEOPTION_ROWS: i32 = 0x00004;
use crate::plan::consts::RELKIND_RELATION_WORD as RELKIND_RELATION;
fn period_const_day(c: Option<PgRef<'_, sys::Node>>) -> Option<f64> {
    let constant = c?.cast::<sys::Const>().filter(|k| !k.constisnull())?;
    let value = super::card::const_integer(constant) as f64;
    match constant.consttype() {
        DATEOID => Some(value),
        TIMESTAMPOID | TIMESTAMPTZOID => Some((value / USECS_PER_DAY_F).floor()),
        _ => None,
    }
}
/// The attribute whose periods bound the range joins, their days and what `cb` charges for them.
#[derive(Default)]
pub(super) struct JoinPeriods {
    pub att: i16,
    pub window_days: f64,
    pub cost: f64,
}
type Var<'a> = PgRef<'a, sys::Var>;
/// The bound variables that the comparisons of a relation's join clauses put on one column.
#[derive(Default)]
struct Bounds<'a> {
    lo: Option<(Var<'a>, bool)>,
    hi: Option<(Var<'a>, bool)>,
    att: i16,
}
impl<'a> Bounds<'a> {
    fn add(&mut self, op: PgRef<'a, sys::OpExpr>, relid: u32) -> Result<(), SiftError> {
        let args = op.args();
        let (Some(col), Some(other)) = (range_join_strip_var(args.get(0)), range_join_strip_var(args.get(1))) else {
            return Ok(());
        };
        if col.varno() as u32 != relid || other.varno() as u32 == relid || other.varattno() <= 0 {
            return Ok(());
        }
        let strategy = backend::win_scope::range_win::compare_type(op.opno().into(), col.vartype().into())?;
        match strategy {
            4 | 5 => self.lo = Some((other, strategy == 5)),
            1 | 2 => self.hi = Some((other, strategy == 1)),
            _ => return Ok(()),
        }
        self.att = col.varattno();
        Ok(())
    }
}
pub(super) type PeriodCost = unsafe extern "C" fn(f64, f64, *mut core::ffi::c_void) -> f64;
impl JoinPeriods {
    fn add(&mut self, att: i16, lo: f64, hi: f64, cb: PeriodCost, ctx: NodeOpt<'_>) -> Result<(), SiftError> {
        if hi >= lo {
            self.window_days += hi - lo + 1.0;
            self.cost += unsafe { sift_pg_base::pg::pg_try_call(|| cb(lo, hi, ctx.as_ptr().cast()))? };
            self.att = att;
        }
        Ok(())
    }
    /// The periods of one range join, from range constants or from pairs of bound constants.
    fn join(
        &mut self,
        root: PlanRootOpt<'_>,
        rel: PgRef<'_, sys::RelOptInfo>,
        cb: PeriodCost,
        ctx: NodeOpt<'_>,
    ) -> Result<(), SiftError> {
        let relid = rel.relid();
        let mut bounds = Bounds::default();
        for restriction in rel.joininfo().of::<sys::RestrictInfo>() {
            let Some(clause) = restriction.clause().filter(|c| c.tag() == NodeTag::T_OpExpr) else {
                continue;
            };
            let Some(op) = clause.cast::<sys::OpExpr>().filter(|op| op.args().len() == 2) else {
                continue;
            };
            let Some((col, other)) = range_join_clause_vars(Some(clause), relid) else {
                bounds.add(op, relid)?;
                continue;
            };
            if let Some(ranges) = range_join_dim_range_consts(root, other)? {
                for range in ranges {
                    let dv = crate::plan::host::pg::range_dates(opt_abi(range))?;
                    if dv.valid != 0 {
                        self.add(col.varattno(), dv.lo, dv.hi, cb, ctx)?;
                    }
                }
            }
        }
        self.bounded(root, &bounds, cb, ctx)
    }
    fn bounded(
        &mut self,
        root: PlanRootOpt<'_>,
        bounds: &Bounds<'_>,
        cb: PeriodCost,
        ctx: NodeOpt<'_>,
    ) -> Result<(), SiftError> {
        let (Some((lo_var, lo_strict)), Some((hi_var, hi_strict)), Some(planner)) =
            (bounds.lo, bounds.hi, sys_ref(root))
        else {
            return Ok(());
        };
        let vn = lo_var.varno() as u32;
        if vn != hi_var.varno() as u32 || vn == 0 || vn >= planner.simple_rel_array_size().max(0) as u32 {
            return Ok(());
        }
        let rte = planner.rte(vn);
        let (Some(los), Some(his)) = (
            range_join_list_vals(root, rte, lo_var.varattno().into(), false)?,
            range_join_list_vals(root, rte, hi_var.varattno().into(), false)?,
        ) else {
            return Ok(());
        };
        if los.len() != his.len() {
            return Ok(());
        }
        for (lo, hi) in los.iter().zip(his) {
            let (Some(mut lo), Some(mut hi)) = (period_const_day(lo), period_const_day(hi)) else {
                continue;
            };
            if lo_strict {
                lo += 1.0;
            }
            if hi_strict {
                hi -= 1.0;
            }
            self.add(bounds.att, lo, hi, cb, ctx)?;
        }
        Ok(())
    }
}
pub(super) fn range_join_periods_rs(
    root: PlanRootOpt<'_>,
    rel: PlanRelOpt<'_>,
    spec: &CSiftAggSpec,
    cb: PeriodCost,
    ctx: NodeOpt<'_>,
) -> Result<Option<JoinPeriods>, SiftError> {
    let Some(rel) = sys_ref(rel).filter(|_| root.is_some() && !spec.ext.is_null()) else {
        return Ok(None);
    };
    // SAFETY: a spec holds its extension while it is priced.
    let ext = unsafe { &*spec.ext.cast_const() };
    let mut periods = JoinPeriods::default();
    for xd in &ext.dim[..ext.ndims.max(0) as usize] {
        if xd.mode != 5 || xd.fsrc[0] != 0 || xd.kx[0] != 0 {
            continue; // only SAGG_J_RANGE_SMALL (= 5)
        }
        periods.join(root, rel, cb, ctx)?;
    }
    Ok((periods.window_days > 0.0 && periods.att > 0).then_some(periods))
}
fn win_frame_off_const(value: Option<PgRef<'_, sys::Const>>) -> Option<i64> {
    let ci = query::const_info(Some(value?));
    (ci.is_null == 0 && matches!(ci.typid as u32, INT8OID | INT4OID)).then_some(ci.integer)
}
pub fn win_frame_rs(wc: PgRef<'_, sys::WindowClause>) -> Option<(c_int, bool, stream_abi::CSiftWinFrame)> {
    let wi = query::node_fields::window(Some(wc));
    let start = win_frame_off_const(planner_node(&wi.start));
    let end = win_frame_off_const(planner_node(&wi.end));
    sift_rs_win_parse_frame(
        wi.options as c_int,
        !wi.start.is_null(),
        start.is_some(),
        start.unwrap_or(0),
        !wi.end.is_null(),
        end.is_some(),
        end.unwrap_or(0),
    )
}
pub(super) fn win_rolling_frame_rs(
    wc: Option<PgRef<'_, sys::WindowClause>>,
    out: NodeOpt<'_>,
) -> Result<bool, SiftError> {
    let Some((range, custom, frame)) = wc.and_then(win_frame_rs) else { return Ok(false) };
    let (fstart, fend) = if custom {
        let Some(offsets) = sift_rs_win_validate_rolling_frame(frame, query::window_offset() as i32) else {
            return Ok(false);
        };
        offsets
    } else {
        (0, 0)
    };
    crate::plan::host::exec::bridge::set_frame(
        out,
        i64::from(range),
        i64::from(fstart),
        i64::from(fend),
        u64::from(custom),
    )?;
    Ok(true)
}
fn win_clause_prefix_of(pref: PgListRef<'_, sys::Node>, full: PgListRef<'_, sys::Node>) -> Result<bool, SiftError> {
    if pref.len() > full.len() {
        return Ok(false);
    }
    for (p, f) in pref.iter().zip(full.iter()) {
        if !pg_equal(p, f)? {
            return Ok(false);
        }
    }
    Ok(true)
}
pub fn win_compat_order_rs(
    wcs: PgListRef<'_, sys::Node>,
    target_exprs: PgListRef<'_, sys::Node>,
) -> Result<Option<usize>, SiftError> {
    let Some(first) = wcs.get(0) else { return Ok(None) };
    let mut best = 0;
    let get_wc = |w: *mut PgNode| {
        let wi = query::node_fields::window(planner_node(&w));
        (wi.options as i32, wi.order, wi.partition, wi.reference as u32) // (frameOptions, orderClause, partitionClause, winref)
    };
    let mut best_ord_len = list_len(planner_node(&get_wc(first.as_ptr().cast()).1));
    for (index, wc) in wcs.iter().enumerate().skip(1) {
        let Some(wc) = wc else { continue };
        let wc = wc.as_ptr().cast();
        let olen = list_len(planner_node(&get_wc(wc).1));
        if olen > best_ord_len {
            best = index;
            best_ord_len = olen;
        }
    }
    let (_, best_ord, best_part, _) = get_wc(wcs.get(best).as_ptr().cast());
    let best_ord_l = unsafe { PgListRef::from_raw(best_ord.cast()) };
    for wc in wcs.iter().flatten() {
        let (fopts, ord, part, winref) = get_wc(wc.as_ptr().cast());
        let ord_l = unsafe { PgListRef::from_raw(ord.cast()) };
        if !pg_equal(planner_node(&part), planner_node(&best_part))? || !win_clause_prefix_of(ord_l, best_ord_l)? {
            return Ok(None);
        }
        if ord_l.len() < best_ord_len as usize {
            let rows_frame = (fopts & FRAMEOPTION_ROWS) != 0;
            if ord.is_null() {
                return Ok(None);
            }
            let calls = backend::run::window_vars(target_exprs)?;
            for call in calls.of::<sys::WindowFunc>().filter(|call| call.winref() == winref) {
                let func = pg::function_info(call.winfnoid().into())?;
                if func.namespace as u32 != PG_CATALOG_NAMESPACE
                    || func.name.is_null()
                    || !sift_rs_win_prefix_func_ok(
                        unsafe { core::ffi::CStr::from_ptr(func.name.cast()) }.to_bytes(),
                        rows_frame,
                    )
                {
                    return Ok(None);
                }
            }
        }
    }
    Ok(Some(best))
}
fn scope_list_to_i32(list: Option<PgRef<'_, sys::Node>>) -> Vec<i32> {
    list.and_then(|node| node.cells::<i32>()).unwrap_or_default().iter().collect()
}
pub(crate) fn scope_spec_pack<'a>(cx: McxtRef<'a>, spec: &CScopeSpec) -> Result<PgListRef<'a, sys::Node>, SiftError> {
    let ints = PgListBuf::<i32>::list_in(cx, &scope_spec_ints(spec))?;
    let extra = PgListBuf::<i32>::list_in(cx, &scope_spec_extra_ints(spec))?;
    cx.switch(|| backend::win_scope::range_win::periods(spec, ints, extra))
}
fn scope_array<T>(
    cx: McxtRef<'_>,
    count: i32,
    zero: bool,
) -> Result<Option<&mut [core::mem::MaybeUninit<T>]>, SiftError> {
    if count == 0 {
        return Ok(None);
    }
    let _ = zero;
    Ok(Some(cx.alloc_zeroed_slice::<core::mem::MaybeUninit<T>>(count as usize)?))
}
pub(crate) fn scope_spec_unpack_rs(packed: PgListRef<'_, sys::Node>) -> Result<CScopeSpec, SiftError> {
    unsafe {
        let cx = sift_pg_base::pg::context(core::ptr::null_mut());
        macro_rules! buffer {
            ($ty:ty,$count:expr,$zero:expr) => {
                scope_array::<$ty>(cx, $count, $zero)?.map_or(core::ptr::null_mut(), |items| items.as_mut_ptr().cast())
            };
        }
        let v = scope_list_to_i32(packed.get(0));
        let mut counts = [0; 3];
        let mut s = CScopeSpec::new_zeroed();
        s.map_meas = packed.get(1).as_ptr().cast();
        s.period_labels = packed.get(3).as_ptr().cast();
        crate::plan::scope::dim_map::unpack_dimensions(
            packed.get(2).and_then(|n| n.list()).unwrap_or_default(),
            &mut s,
        )?;
        let err =
            sift_rs_scope_spec_unpack_prim_hdr(v.as_ptr(), v.len() as i32, (&raw mut s).cast(), counts.as_mut_ptr());
        if !err.is_null() {
            return Err(SiftError::invalid(super::cstr_opt(err).unwrap_or("scope spec unpack error").to_string()));
        }
        if let Some(extra) = packed.get(4).and_then(|node| node.list()) {
            let quals = extra.get(1).and_then(|node| node.list()).unwrap_or_default();
            let ev = scope_list_to_i32(extra.get(0));
            let mut ec = [0; 5];
            s.topk_dim_exprs = extra.get(2).as_ptr().cast();
            s.map_slot_vals = extra.get(3).as_ptr().cast();
            s.bin_band_vals = extra.get(4).as_ptr().cast();
            s.lc_filter_vals = extra.get(5).as_ptr().cast();
            let qlen = quals.len() as i32;
            let eerr =
                sift_rs_scope_spec_unpack_extra_counts(ev.as_ptr(), ev.len() as i32, qlen, s.nperiods, ec.as_mut_ptr());
            if !eerr.is_null() {
                return Err(SiftError::invalid(
                    super::cstr_opt(eerr).unwrap_or("scope spec extra unpack error").to_string(),
                ));
            }
            s.key_rel_groups = buffer!(CScopeKeyGroup, ec[0], false);
            s.topk_dims = buffer!(CScopeTopkDim, ec[1], false);
            s.period_shift = buffer!(PgInterval, ec[2], false);
            s.lookups = buffer!(CScopeLookupJoin, ec[3], true);
            s.lookup_groups = buffer!(CScopeLookupGroup, ec[4], true);
            sift_rs_scope_spec_unpack_extra_body(
                ev.as_ptr(),
                ev.len() as i32,
                qlen,
                (&raw mut s).cast(),
                s.key_rel_groups.cast(),
                s.topk_dims.cast(),
                s.period_shift.cast(),
                s.lookups.cast(),
                s.lookup_groups.cast(),
            );
            let dims = crate::guard::opt_slice_mut(s.topk_dims, ec[1] as usize);
            for (dim, qual) in dims.iter_mut().zip(quals.iter()) {
                dim.quals = qual.as_ptr().cast();
            }
        }
        s.col = buffer!(c_int, counts[0], false);
        s.bound_strat = buffer!(c_int, counts[1], false);
        s.agg = buffer!(CSiftAggCall, counts[2].max(1), false);
        sift_rs_scope_spec_unpack_prim_body(v.as_ptr(), v.len() as i32, s.col, s.bound_strat, s.agg);
        Ok(s)
    }
}
pub fn scope_read_indexes_rs(heap: &sift_abi::HostRel) -> Result<PgOidList<'_>, SiftError> {
    let cat = query::catalog_oids();
    if cat.col_am == 0 && cat.scope_am == 0 {
        return Ok(Default::default());
    }
    backend::win_scope::range_win::find_indexes(heap, cat.col_am, cat.scope_am)
}
fn scope_rw_see_table(
    relid: u32,
    seen: &mut HashSet<u32, sift_abi::hash::FxBuildHasher>,
    keys: &mut ScopeKeys,
) -> Result<(), SiftError> {
    if !seen.insert(relid) {
        return Ok(());
    }
    for (lr, vr, lk) in backend::win_scope::range_win::range_relation(relid as u64)? {
        keys.columns.push((lr, i32::from(lk)));
        keys.relations.insert(lr);
        if vr != 0 {
            keys.relations.insert(vr);
        }
    }
    Ok(())
}
fn scope_rw_tables<'a>(
    n: super::Expr<'a>,
    visit: &mut impl FnMut(PgRef<'a, sys::RangeTblEntry>) -> Result<bool, SiftError>,
) -> Result<bool, SiftError> {
    walk_query_tree(n, QTW_EXAMINE_RTES_BEFORE, &mut |node, _| {
        let Some(rte) = node.and_then(PgRef::cast::<sys::RangeTblEntry>) else { return Ok(WalkCtrl::Recurse) };
        Ok(if visit(rte)? { WalkCtrl::Stop } else { WalkCtrl::Skip })
    })
}
fn scope_rw_table(
    n: PgRef<'_, sys::RangeTblEntry>,
    seen: &mut HashSet<u32, sift_abi::hash::FxBuildHasher>,
    keys: &mut ScopeKeys,
) -> Result<bool, SiftError> {
    let rti = query::rte_info(Some(n));
    if rti.kind == RTE_RELATION && rti.relkind == RELKIND_RELATION {
        scope_rw_see_table(rti.relid as u32, seen, keys)?;
    } else if rti.kind == RTE_RELATION && rti.relkind == RELKIND_PARTITIONED_TABLE {
        let fa = pg::inheritors(rti.relid, i64::from(sift_pg_base::pg::LockMode::ACCESS_SHARE.as_raw()))?;
        for leaf in planner_oids(&fa.cast()).iter() {
            if pg::relation_kind(leaf as u64)? == RELKIND_RELATION {
                scope_rw_see_table(leaf, seen, keys)?;
            }
        }
    }
    Ok(false)
}
impl ScopeRewrite for PgOnlyHost {
    type Query<'a> = PgRef<'a, sys::Query>;
    fn query_parts(&self, query: Self::Query<'_>) -> (u64, u64) {
        (query.rtable().as_ptr() as u64, query.jointree().as_ptr() as u64)
    }
    fn collect_scopes(&self, root: Self::Query<'_>) -> Result<ScopeKeys, SiftError> {
        let mut seen: HashSet<u32, sift_abi::hash::FxBuildHasher> = HashSet::default();
        let mut keys = ScopeKeys::default();
        scope_rw_tables(Some(root.node()), &mut |n| scope_rw_table(n, &mut seen, &mut keys))?;
        Ok(keys)
    }
    fn queries<'a>(&self, root: Self::Query<'a>) -> Result<Vec<Self::Query<'a>>, SiftError> {
        let mut queries = Vec::new();
        walk_query_tree(Some(root.node()), 0, &mut |node, _| {
            if let Some(q) = node.and_then(PgRef::cast::<sys::Query>) {
                queries.push(q);
            }
            Ok(WalkCtrl::Recurse)
        })?;
        Ok(queries)
    }
    fn reads_relations(&self, query: u64, relations: &HashSet<u32>) -> Result<bool, SiftError> {
        scope_rw_tables(planner_node(&node_ptr(query)), &mut |n| {
            let rte = query::rte_info(Some(n));
            Ok(rte.kind == RTE_RELATION && relations.contains(&(rte.relid as u32)))
        })
    }
    fn make_in(&self, clause: u64, target: u64) -> Result<u64, SiftError> {
        Ok(u64_p(
            backend::win_scope::range_win::window_target(
                required_node(&node_ptr(clause))?,
                required_node(&node_ptr(target))?,
            )?
            .as_ptr(),
        ))
    }
    fn make_array_test(&self, clause: u64, var: u64) -> Result<u64, SiftError> {
        Ok(u64_p(
            backend::win_scope::range_win::window_expr(
                required_node(&node_ptr(clause))?,
                required_node(&node_ptr(var))?,
            )?
            .as_ptr(),
        ))
    }
    fn set_quals(&self, jointree: u64, quals: u64) {
        if let Some(tree) = planner_node(&node_ptr(jointree)) {
            query::node_fields::set_quals(tree, planner_node(&(quals as *mut _)));
        }
    }
}
pub(super) fn win_datum_rs(s_p: NodeOpt<'_>, f: i32, v_p: NodeOpt<'_>) -> Result<u64, SiftError> {
    unsafe {
        let s = &*s_p.as_ptr().cast_const().cast::<CSiftAggWindowSpec>();
        let fu = f as usize;
        let (fs, v) = (
            &sift_pg_base::guard::opt_slice(s.win.funcs, fu + 1)[fu],
            *v_p.as_ptr().cast_const().cast::<CSiftWinVal>(),
        );
        use sift_pg_agg_exec::consts::{SWIN_AVG, SWIN_FIRST_VALUE, SWIN_LAG, SWIN_LEAD, SWIN_MAX, SWIN_MIN, SWIN_SUM};
        use stream_abi::{SWIN_CUME_DIST, SWIN_LAST_VALUE, SWIN_NTH_VALUE, SWIN_NTILE, SWIN_PERCENT_RANK};
        match fs.kind {
            SWIN_NTILE => Ok(sift_abi::datum::from_i32(v.as_i64() as i32) as u64),
            SWIN_PERCENT_RANK | SWIN_CUME_DIST => Ok(v.raw[0]),
            SWIN_SUM => {
                if fs.arg_type == SVEC_F64 {
                    return Ok(v.raw[0]);
                }
                let res_ty = sift_pg_base::guard::opt_slice(s.res_typid, fu + 1)[fu];
                let lo = v.raw[0];
                let hi = v.raw[1] as i64;
                if res_ty == NUMERICOID {
                    return crate::plan::host::exec::bridge::scaled_numeric(lo, hi, 0);
                }
                let sign_ext = if (lo as i64) < 0 { -1i64 } else { 0i64 };
                if hi != sign_ext {
                    crate::plan::host::pg::bigint_overflow()?;
                }
                Ok(lo)
            }
            SWIN_AVG => {
                if fs.arg_type == SVEC_F64 {
                    return Ok(v.raw[0]);
                }
                let lo = v.raw[0];
                let hi_w = v.raw[1];
                let coef_hi = (hi_w as u32 as i32) as i64;
                let scale = ((hi_w >> 32) as u32 as i32) as i64;
                crate::plan::host::exec::bridge::scaled_numeric(lo, coef_hi, scale)
            }
            SWIN_MIN | SWIN_MAX | SWIN_LAG | SWIN_LEAD | SWIN_FIRST_VALUE | SWIN_LAST_VALUE | SWIN_NTH_VALUE => {
                let arg_ty = sift_pg_base::guard::opt_slice(s.arg_typid, fu + 1)[fu];
                let arg_sc = i64::from(sift_pg_base::guard::opt_slice(s.arg_scale, fu + 1)[fu]);
                if fs.arg_type == SVEC_STRVIEW || fs.arg_type == SVEC_DATUM {
                    let ty = if fs.arg_type == SVEC_STRVIEW { 0 } else { arg_ty as u64 };
                    return backend::win_scope::range_win::datum_layout(v.raw[0], ty);
                }
                if fs.arg_type == SVEC_NUM64 || fs.arg_type == SVEC_NUM128 {
                    let lo = v.raw[0];
                    let hi = if fs.arg_type == SVEC_NUM64 {
                        if (lo as i64) < 0 { -1i64 } else { 0i64 }
                    } else {
                        v.raw[1] as i64
                    };
                    return crate::plan::host::exec::bridge::scaled_numeric(lo, hi, arg_sc);
                }
                if arg_ty == FLOAT8OID {
                    return Ok(v.raw[0]);
                }
                if arg_ty == FLOAT4OID {
                    return Ok(sift_pg_base::pg::float4::datum(v.as_f64()) as u64);
                }
                Ok(sift_abi::datum::from_int(arg_ty, v.as_i64()) as u64)
            }
            _ => Ok(v.raw[0]),
        }
    }
}
pub fn scope_rewrite_rs(q: Option<PgRef<'_, sys::Query>>) -> Result<bool, SiftError> {
    q.map_or(Ok(false), |q| run_scope_rewrite(&PgOnlyHost, q))
}
pub(super) fn export_datebin_raise(s: u32) -> Result<(), SiftError> {
    crate::plan::host::pg::datebin_check(u64::from(s))
}
pub(super) use crate::plan::host::exec::bridge::average_numeric as export_numavg_datum;
