use crate::pg::{NodeOpt, PlanIndexOpt, PlanRelOpt};
use crate::plan::abi::rewrite::CSiftStoreSchema;
use crate::plan::abi::star::CSiftStarPush;
use crate::plan::host::exec::bridge;
use crate::plan::pb::backend::jstar_fuse;
use crate::plan::pb::exports::*;
use crate::plan::pb::{node_list, planner_root, typed};
use core::mem::MaybeUninit;
use sift_abi::PgNode;
use sift_host::SiftError;
use sift_pg_agg_abi::{
    agg::{CSiftAggSpec, CSiftAggXDim},
    plan_star::CSiftStarDim,
};
use sift_pg_base::pg::borrow::{PgListRef, PgRef, PgRefOpt};
use sift_pg_sys::pg as sys;
pub unsafe fn sift_agg_join_key_share(
    r: NodeOpt<'_>,
    f: PlanRelOpt<'_>,
    ld: i16,
    fv: NodeOpt<'_>,
    dm: PlanRelOpt<'_>,
    dv: NodeOpt<'_>,
    ks: NodeOpt<'_>,
) -> f64 {
    let (share, keys) =
        planner_entry(|| crate::plan::pb::cost_share::join_key_share_rs(planner_root(r), f, ld, fv, dm, dv));
    if ks.is_some() {
        unsafe { core::ptr::write_unaligned(ks.as_ptr().cast::<f64>(), keys) }
    }
    share
}
pub extern "C" fn sift_agg_card_leaf(ix: PlanIndexOpt<'_>, c: c_int) -> c_int {
    planner_entry(|| crate::plan::pb::cost::card_leaf_rs(ix, c))
}
pub extern "C" fn sift_agg_open_cost(
    r: PlanRootOpt<'_>,
    l: PlanRelOpt<'_>,
    s: &CSiftAggSpec,
    ri: u32,
    tb: bool,
) -> f64 {
    planner_entry(|| crate::plan::pb::cost_scan::open_cost_rs(r, l, s, ri, tb))
}
pub extern "C" fn sift_agg_table_prune(r: PlanRootOpt<'_>, ri: u32, cl: PgListRef<'_, sys::Node>, ld: i16) -> f64 {
    planner_entry(|| crate::plan::pb::price::table_prune_rs(r, ri, cl, ld))
}
pub extern "C" fn sift_agg_in_lists_cost(ix: PlanIndexOpt<'_>, cl: PgListRef<'_, sys::Node>) -> f64 {
    planner_entry(|| crate::plan::pb::price_bytes::export_in_lists_cost(ix, cl))
}
pub unsafe extern "C" fn sift_agg_scan_price(
    r: PlanRootOpt<'_>,
    l: PlanRelOpt<'_>,
    ix: PlanIndexOpt<'_>,
    k: i16,
    vq: PgListRef<'_, sys::Node>,
    op: *mut f64,
    tt: *mut f64,
) {
    planner_entry(|| {
        let (open, total) = crate::plan::pb::price_bytes::scan_price_rs(r, l, ix, k, vq.node())?;
        unsafe {
            if !op.is_null() {
                op.write_unaligned(open);
            }
            if !tt.is_null() {
                tt.write_unaligned(total);
            }
        }
        Ok(())
    })
}
pub extern "C" fn sift_agg_dim_cost(
    r: crate::plan::pb::RootOpt<'_>,
    c: crate::plan::pb::PathOpt<'_>,
    f: crate::plan::pb::RelOpt<'_>,
) -> f64 {
    planner_entry(|| crate::plan::pb::read_plan::enabled_dim_price(r, c, false, 0, f))
}
pub extern "C" fn cte_runs_agg_scan(s: crate::plan::pb::StmtOpt<'_>) -> bool {
    planner_entry(|| crate::plan::pb::cte::cte_runs_agg_scan_rs(opt_abi(s)))
}
pub extern "C" fn sift_agg_index_advice(b: Option<PgRef<'_, HostRel>>, spec: Option<&CSiftAggSpec>) -> *mut c_char {
    planner_entry(|| {
        let Some(spec) = spec else { return Ok(ptr::null_mut()) };
        let Some(sql) = crate::plan::pb::gsets::index_advice_rs(opt_abi(b), spec)? else { return Ok(ptr::null_mut()) };
        sift_pg_base::pg::gateway::pstrdup_checked(&sql)
    })
}
pub extern "C" fn sift_agg_compile_aggregate(
    root: crate::plan::pb::RootOpt<'_>,
    input: crate::plan::pb::RelOpt<'_>,
    output: crate::plan::pb::RelOpt<'_>,
    ix: Option<PgRef<'_, sys::IndexOptInfo>>,
    ir: Option<PgRef<'_, HostRel>>,
    table: Option<&CSiftStoreSchema>,
    extra: Option<PgRef<'_, sift_abi::PgGroupPathExtra>>,
    spec: &mut MaybeUninit<CSiftAggSpec>,
    stl: &mut MaybeUninit<*mut sys::List>,
    ge: &mut MaybeUninit<*mut sys::List>,
) -> bool {
    planner_entry(|| {
        let mut targets = None;
        let mut exprs = PgListRef::NIL;
        let ok = crate::plan::pb::gsets::compile_aggregate_rs(
            root,
            input,
            output,
            ix,
            ir,
            table,
            opt_abi(extra),
            spec,
            &mut targets,
            &mut exprs,
        )?;
        ge.write(exprs.as_ptr());
        if ok {
            stl.write(targets.as_ptr().cast());
        }
        Ok(ok)
    })
}
pub extern "C" fn sift_agg_star_fit_push(
    x: Option<&CSiftAggXDim>,
    d: Option<&CSiftStarDim>,
    k: c_int,
    o: Option<&mut MaybeUninit<CSiftStarPush>>,
) -> bool {
    let (Some(x), Some(d), Some(out)) = (x, d, o) else { return false };
    planner_entry(|| {
        let Some((push, ok)) = crate::plan::pb::join_star::write_star_push(x, d, k, None)? else { return Ok(false) };
        out.write(push);
        Ok(ok)
    })
}
pub unsafe extern "C" fn sift_agg_star_scan_keys(
    r: *mut sift_abi::handles::SiftAggStarRun,
    ix: *mut sift_abi::HostRel,
    ks: *mut sys::ScanKeyData,
    nk: c_int,
    im: u32,
    n: *mut i32,
) -> *mut sys::ScanKeyData {
    planner_entry(|| unsafe {
        bridge::tail::star_keys(
            &mut *r.cast(),
            &*ix.cast(),
            sift_pg_base::guard::opt_slice(ks, nk as usize),
            &mut *n,
            im.into(),
        )
    })
}
pub unsafe fn sift_agg_series_quals(sh: NodeOpt<'_>) -> Result<bool, SiftError> {
    jstar_fuse::join_inputs::element_column(sh)
}
pub fn sift_agg_semi_paths(
    root: PgRef<'_, sys::PlannerInfo>,
    join: PgRef<'_, sys::RelOptInfo>,
    outer: PgRef<'_, sys::RelOptInfo>,
    inner: PgRef<'_, sys::RelOptInfo>,
    kind: c_int,
    extra: Option<PgRef<'_, sys::JoinPathExtraData>>,
) {
    let mut paths = crate::plan::host::pg::RelationPaths::new(join);
    planner_entry(|| {
        crate::plan::pb::join_star::semi_paths_rs(
            root,
            &mut paths,
            outer,
            inner,
            kind as u64,
            crate::pg::opt_abi(extra),
        )
    })
}
pub unsafe fn sift_agg_card_group_estimate(
    r: NodeOpt<'_>,
    l: PlanRelOpt<'_>,
    ix: PlanIndexOpt<'_>,
    g: NodeOpt<'_>,
    rw: f64,
) -> Result<f64, SiftError> {
    crate::plan::pb::cost::card_group_estimate_rs(planner_root(r), l, ix, node_list(g), rw)
}
pub unsafe fn sift_agg_key_skew(r: NodeOpt<'_>, l: PlanRelOpt<'_>, at: i16) -> f64 {
    planner_entry(|| crate::plan::pb::price::key_skew_or_excess(planner_root(r), l, at, None))
}
pub use crate::plan::pb::price::reported_groups_rs as sift_agg_reported_groups;
pub fn sift_agg_lead_heap_att(ix: PlanIndexOpt<'_>) -> Result<i16, SiftError> {
    crate::plan::pb::price::lead_heap_att_rs(ix)
}
pub unsafe fn sift_agg_index_prune(
    r: NodeOpt<'_>,
    l: PlanRelOpt<'_>,
    ix: PlanIndexOpt<'_>,
    cl: NodeOpt<'_>,
) -> Result<f64, SiftError> {
    crate::plan::pb::price::index_prune_rs(planner_root(r), l, ix, node_list(cl))
}
pub unsafe fn sift_agg_index_parts(ix: PlanIndexOpt<'_>) -> Result<f64, SiftError> {
    crate::plan::pb::price::with_index_view(ix, |view| Ok(crate::plan::pb::price::stats_parts(view)))
}
pub unsafe fn sift_agg_scope_join_cost(c: NodeOpt<'_>, f: u32) -> Result<f64, SiftError> {
    crate::plan::pb::read_plan::enabled_dim_price(None, typed(c), true, f, None)
}
pub unsafe fn sift_gset_having_safe(q: NodeOpt<'_>) -> Result<bool, SiftError> {
    crate::plan::pb::gsets::gset_having_safe_rs(typed(q))
}
pub unsafe fn sift_agg_scope_index_advice(p: NodeOpt<'_>, d: NodeOpt<'_>, f: i16, m: i16) -> Result<(), SiftError> {
    crate::plan::pb::gsets::scope_index_advice_rs(p, typed(d), f, m)
}
pub use crate::plan::pb::backend::cte_gsets::gsets::score_column as sift_agg_score_col;
pub unsafe fn sift_agg_reads_other_score(r: NodeOpt<'_>, ri: u32) -> Result<bool, SiftError> {
    crate::plan::pb::gsets::reads_other_score_rs(typed(r), ri)
}
pub use crate::plan::pb::gsets::source_group_path_rs as sift_agg_source_group_path;
pub use crate::plan::pb::gsets::{compile_text_rs as sift_agg_compile_text, text_qual_rs as sift_agg_text_qual};
pub unsafe fn sift_agg_series_rte(
    r: NodeOpt<'_>,
    f: PlanRelOpt<'_>,
    l: PlanRelOpt<'_>,
    fn_: NodeOpt<'_>,
) -> Result<bool, SiftError> {
    unsafe {
        match crate::plan::pb::join_star::series_rte_rs(
            PgRef::from_raw(r.as_ptr().cast()),
            PgRef::from_raw(f.as_ptr().cast()),
            PgRef::from_raw(l.as_ptr().cast()),
        )? {
            Some(node) => {
                *fn_.as_ptr().cast::<*const PgNode>() = node.as_ptr().cast_const().cast();
                Ok(true)
            }
            None => Ok(false),
        }
    }
}
