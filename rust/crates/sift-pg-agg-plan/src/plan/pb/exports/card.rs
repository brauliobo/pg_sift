use crate::pg::{NodeOpt, PlanIndexOpt, PlanRelOpt};
use crate::plan::pb::backend::jstar_fuse;
use crate::plan::pb::exports::*;
use sift_abi::{HostIndexOptInfo, HostPlannerInfo, HostRelOptInfo, PgList, PgNode};
use sift_host::SiftError;
use sift_pg_base::pg::borrow::{PgListRef, PgRef, PgRefOpt};
use sift_pg_sys::pg as sys;
pub unsafe extern "C" fn sift_agg_base_lead_att(ri: u32, tb: bool, ix: *mut HostIndexOptInfo) -> i16 {
    planner_entry(|| crate::plan::pb::cost_share::base_lead_att(ri, tb, ix))
}
pub unsafe fn sift_agg_join_key_share(
    r: NodeOpt<'_>,
    f: PlanRelOpt<'_>,
    ld: i16,
    fv: NodeOpt<'_>,
    dm: PlanRelOpt<'_>,
    dv: NodeOpt<'_>,
    ks: NodeOpt<'_>,
) -> f64 {
    let (share, keys) = planner_entry(|| {
        crate::plan::pb::cost_share::join_key_share_rs(unsafe { PgRef::from_raw(r.as_ptr().cast()) }, f, ld, fv, dm, dv)
    });
    if ks.is_some() {
        unsafe { core::ptr::write_unaligned(ks.as_ptr().cast::<f64>(), keys) }
    }
    share
}
pub unsafe extern "C" fn sift_agg_card_leaf(ix: *mut HostIndexOptInfo, c: c_int) -> c_int {
    planner_entry(|| crate::plan::pb::cost::card_leaf_rs(ix, c))
}
pub unsafe extern "C" fn sift_agg_quals_sel(r: *mut HostPlannerInfo, q: *mut PgList, vr: c_int) -> f64 {
    planner_entry(|| crate::plan::pb::cost_scan::quals_sel_rs(r, q.cast(), vr))
}
pub fn sift_agg_distinct_sort_cost(r: *mut PgNode, g: f64) -> Result<f64, SiftError> {
    crate::plan::pb::cost_scan::distinct_sort_cost_rs(unsafe { PgRef::from_raw(r.cast()) }, g)
}
pub unsafe extern "C" fn sift_agg_open_cost(
    r: *mut PgNode,
    l: *mut HostRelOptInfo,
    s: *mut PgNode,
    ri: u32,
    tb: bool,
) -> f64 {
    planner_entry(|| crate::plan::pb::cost_scan::open_cost_rs(r.cast(), l, s.cast_const().cast(), ri, tb))
}
pub unsafe extern "C" fn sift_agg_clause_prune(r: *mut HostPlannerInfo, cl: *mut PgList, ld: i16) -> f64 {
    planner_entry(|| crate::plan::pb::price::clause_prune_rs(r, cl.cast(), ld))
}
pub unsafe extern "C" fn sift_agg_table_prune(r: *mut HostPlannerInfo, ri: u32, cl: *mut PgList, ld: i16) -> f64 {
    planner_entry(|| crate::plan::pb::price::table_prune_rs(r, ri, cl.cast(), ld))
}
pub unsafe extern "C" fn sift_agg_in_lists_cost(ix: *mut HostIndexOptInfo, cl: *mut PgNode) -> f64 {
    planner_entry(|| unsafe {
        crate::plan::pb::price_bytes::export_in_lists_cost(PgRef::from_raw(ix), PgRef::from_raw(cl))
    })
}
pub unsafe fn sift_agg_agg_cost(
    r: NodeOpt<'_>,
    l: PlanRelOpt<'_>,
    ix: PlanIndexOpt<'_>,
    s: NodeOpt<'_>,
    g: f64,
    st: NodeOpt<'_>,
    tt: NodeOpt<'_>,
) -> Result<(), SiftError> {
    let (start, total) = (|| {
        crate::plan::pb::price_bytes::agg_cost_rs(
            unsafe { PgRef::from_raw(r.as_ptr().cast()) },
            l,
            ix,
            s.as_ptr().cast_const().cast(),
            g,
        )
    })()?;
    unsafe {
        if st.is_some() {
            core::ptr::write_unaligned(st.as_ptr().cast::<f64>(), start);
        }
        if tt.is_some() {
            core::ptr::write_unaligned(tt.as_ptr().cast::<f64>(), total);
        }
    }
    Ok(())
}
pub unsafe extern "C" fn sift_agg_scan_price(
    r: *mut PgNode,
    l: *mut HostRelOptInfo,
    ix: *mut HostIndexOptInfo,
    k: i16,
    vq: *mut PgNode,
    op: *mut PgNode,
    tt: *mut PgNode,
) {
    unsafe {
        planner_entry(|| {
            let (open, total) = crate::plan::pb::price_bytes::scan_price_rs(r.cast(), l, ix, k, vq)?;
            if !op.is_null() {
                core::ptr::write_unaligned(op.cast::<f64>(), open);
            }
            if !tt.is_null() {
                core::ptr::write_unaligned(tt.cast::<f64>(), total);
            }
            Ok(())
        })
    }
}
pub unsafe extern "C" fn sift_agg_dim_cost(r: *mut PgNode, c: *mut PgNode, f: *mut HostRelOptInfo) -> f64 {
    planner_entry(|| crate::plan::pb::read_plan::export_dim_cost(r, c, f))
}
pub unsafe extern "C" fn cte_runs_agg_scan(s: *mut PgNode) -> bool {
    planner_entry(|| crate::plan::pb::cte::cte_runs_agg_scan_rs(unsafe { PgRef::from_raw(s) }))
}
pub unsafe extern "C" fn sift_agg_index_advice(b: *mut PgNode, s: *mut PgNode) -> *mut PgNode {
    planner_entry(|| unsafe {
        let Some(sp) = s.cast::<sift_pg_agg_abi::agg::CSiftAggSpec>().as_ref() else {
            return Ok(core::ptr::null_mut());
        };
        let Some(sql) = crate::plan::pb::gsets::index_advice_rs(PgRef::from_raw(b), sp)? else {
            return Ok(core::ptr::null_mut());
        };
        Ok(crate::plan::pb::pg_pstrdup(&sql)?.cast())
    })
}
pub unsafe extern "C" fn sift_agg_compile_aggregate(
    r: *mut PgNode,
    l: *mut PgNode,
    o: *mut PgNode,
    ix: *mut PgNode,
    ir: *mut PgNode,
    tb: *mut PgNode,
    ex_: *mut PgNode,
    sp: *mut PgNode,
    stl: *mut PgNode,
    ge: *mut PgNode,
) -> bool {
    planner_entry(|| unsafe {
        let mut tl = None;
        let mut exprs = PgListRef::NIL;
        let ok = crate::plan::pb::gsets::compile_aggregate_rs(
            PgRef::from_raw(r.cast()),
            PgRef::from_raw(l.cast()),
            PgRef::from_raw(o.cast()),
            PgRef::from_raw(ix),
            PgRef::from_raw(ir.cast()),
            PgRef::from_raw(tb),
            PgRef::from_raw(ex_),
            PgRef::from_raw(sp),
            &mut tl,
            &mut exprs,
        )?;
        *ge.cast::<*mut PgList>() = exprs.as_ptr().cast();
        if ok {
            *stl.cast::<*mut PgNode>() = tl.map_or(core::ptr::null_mut(), PgRef::as_ptr);
        }
        Ok(ok)
    })
}
pub unsafe extern "C" fn sift_agg_star_fit_push(x: *mut PgNode, d: *mut PgNode, k: c_int, o: *mut PgNode) -> bool {
    planner_entry(|| unsafe {
        let (Some(xd), Some(dim), Some(out)) = (
            x.cast::<sift_pg_agg_abi::agg::CSiftAggXDim>().as_ref(),
            d.cast::<sift_pg_agg_abi::plan_star::CSiftStarDim>().as_ref(),
            o.cast::<crate::plan::abi::star::CSiftStarPush>().as_mut(),
        ) else {
            return Ok(false);
        };
        crate::plan::pb::join_star::write_star_push(xd, dim, k, None, out)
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
        let out = jstar_fuse::star_keys(
            PgRef::from_raw(r.cast()),
            PgRef::from_raw(ix.cast()),
            PgRef::from_raw(ks),
            PgRef::from_raw(n),
            im.into(),
            nk.into(),
        )?;
        Ok(out.map_or(core::ptr::null_mut(), PgRef::as_ptr))
    })
}
pub unsafe fn sift_agg_series_quals(sh: NodeOpt<'_>) -> Result<bool, SiftError> {
    jstar_fuse::join_inputs::element_column(sh)
}
pub unsafe extern "C" fn sift_agg_semi_paths(
    r: *mut HostPlannerInfo,
    j: *mut HostRelOptInfo,
    o: *mut HostRelOptInfo,
    i: *mut HostRelOptInfo,
    jt: u32,
    ex: *mut sys::JoinPathExtraData,
) {
    planner_entry(|| unsafe {
        crate::plan::pb::join_star::semi_paths_rs(
            PgRef::from_raw(r.cast()),
            PgRef::from_raw(j.cast()),
            PgRef::from_raw(o.cast()),
            PgRef::from_raw(i.cast()),
            u64::from(jt),
            PgRef::from_raw(ex.cast()),
        )
    })
}
pub unsafe fn sift_agg_cte_root(r: NodeOpt<'_>, t: NodeOpt<'_>) -> Result<*mut PgNode, SiftError> {
    crate::plan::pb::cost_share::export_cte_root(r.as_ptr(), t.as_ptr())
}
pub unsafe fn sift_agg_card_group_estimate(
    r: NodeOpt<'_>,
    l: PlanRelOpt<'_>,
    ix: PlanIndexOpt<'_>,
    g: NodeOpt<'_>,
    rw: f64,
) -> Result<f64, SiftError> {
    crate::plan::pb::cost::card_group_estimate_rs(
        unsafe { PgRef::from_raw(r.as_ptr().cast()) },
        l,
        ix,
        g.as_ptr().cast(),
        rw,
    )
}
pub unsafe fn sift_agg_aggs_row_cost(r: NodeOpt<'_>, s: NodeOpt<'_>) -> Result<f64, SiftError> {
    crate::plan::pb::cost_scan::aggs_row_cost_rs(r.as_ptr().cast(), s.as_ptr().cast_const().cast())
}
pub unsafe fn sift_agg_two_shared_savings(ap: *mut PgList) -> f64 {
    planner_entry(|| Ok(crate::plan::pb::cost_scan::two_shared_savings_rs(ap.cast())))
}
pub unsafe fn sift_agg_two_dim_cost(ap: *mut PgList) -> f64 {
    planner_entry(|| crate::plan::pb::cost_scan::two_dim_cost_rs(unsafe { PgListRef::from_raw(ap.cast()) }))
}
pub unsafe fn sift_agg_var_clustered(r: *mut HostPlannerInfo, v: *mut PgNode, ld: i16) -> f64 {
    planner_entry(|| crate::plan::pb::price::export_var_clustered(r.cast(), v, ld))
}
pub unsafe fn sift_agg_key_skew(r: NodeOpt<'_>, l: PlanRelOpt<'_>, at: i16) -> f64 {
    planner_entry(|| crate::plan::pb::price::key_skew_or_excess(r.as_ptr().cast(), l.as_ptr(), at, None))
}
pub unsafe fn sift_agg_reported_groups(p: NodeOpt<'_>, g: NodeOpt<'_>, gp: f64) -> Result<f64, SiftError> {
    crate::plan::pb::price::reported_groups_rs(p, g.as_ptr().cast(), gp)
}
pub unsafe fn sift_agg_lead_heap_att(ix: PlanIndexOpt<'_>) -> Result<i16, SiftError> {
    Ok(((crate::plan::pb::price::lead_heap_att_rs(ix.as_ptr()).map(i64::from))?) as i16)
}
pub unsafe fn sift_agg_index_prune(
    r: NodeOpt<'_>,
    l: PlanRelOpt<'_>,
    ix: PlanIndexOpt<'_>,
    cl: NodeOpt<'_>,
) -> Result<f64, SiftError> {
    crate::plan::pb::price::index_prune_rs(r.as_ptr().cast(), l.as_ptr(), ix.as_ptr(), cl.as_ptr().cast())
}
pub unsafe fn sift_agg_index_parts(ix: PlanIndexOpt<'_>) -> Result<f64, SiftError> {
    crate::plan::pb::price::index_view(ix.as_ptr()).map(crate::plan::pb::price::stats_parts)
}
pub unsafe fn sift_agg_scope_join_cost(c: NodeOpt<'_>, f: u32) -> Result<f64, SiftError> {
    crate::plan::pb::read_plan::export_scope_join_cost(c, f)
}
pub unsafe fn sift_cte_resolve_values_rtes(q: NodeOpt<'_>, oq: NodeOpt<'_>) -> Result<*mut PgNode, SiftError> {
    let out = unsafe {
        crate::plan::pb::cte::resolve_values_rtes_rs(
            PgRef::from_raw(q.as_ptr().cast()),
            PgListRef::from_raw(oq.as_ptr().cast()),
        )?
    };
    Ok(out.map_or(core::ptr::null_mut(), |r| r.as_ptr().cast()))
}
pub unsafe fn sift_gset_having_safe(q: NodeOpt<'_>) -> Result<bool, SiftError> {
    crate::plan::pb::gsets::gset_having_safe_rs(unsafe { PgRef::from_raw(q.as_ptr().cast()) })
}
pub unsafe fn sift_gset_strip_bounded_arith(q: NodeOpt<'_>, n: NodeOpt<'_>) -> Result<*mut PgNode, SiftError> {
    let out = unsafe { crate::plan::pb::gsets::strip_bounded_arith_mut(PgRef::from_raw(n.as_ptr().cast()), q)? };
    Ok(out.map_or(core::ptr::null_mut(), |r| r.as_ptr().cast()))
}
pub unsafe fn sift_agg_scope_index_advice(p: NodeOpt<'_>, d: NodeOpt<'_>, f: i16, m: i16) -> Result<(), SiftError> {
    unsafe { crate::plan::pb::gsets::scope_index_advice_rs(p, PgRef::from_raw(d.as_ptr().cast()), f, m) }
}
pub unsafe fn sift_agg_score_col(p: NodeOpt<'_>, e: NodeOpt<'_>, o: NodeOpt<'_>) -> Result<bool, SiftError> {
    Ok(crate::plan::pb::gsets::export_score_col(p, e, o)? != 0)
}
pub unsafe fn sift_agg_reads_other_score(r: NodeOpt<'_>, ri: u32) -> Result<bool, SiftError> {
    crate::plan::pb::gsets::reads_other_score_rs(unsafe { PgRef::from_raw(r.as_ptr().cast()) }, ri)
}
pub unsafe fn sift_agg_source_group_path(
    r: NodeOpt<'_>,
    ir: NodeOpt<'_>,
    or_: NodeOpt<'_>,
    s: NodeOpt<'_>,
    ex: NodeOpt<'_>,
    ge: NodeOpt<'_>,
) -> Result<(), SiftError> {
    unsafe {
        crate::plan::pb::gsets::source_group_path_rs(
            PgRef::from_raw(r.as_ptr().cast()),
            PgRef::from_raw(ir.as_ptr().cast()),
            PgRef::from_raw(or_.as_ptr().cast()),
            s,
            ex,
            PgListRef::from_raw(ge.as_ptr().cast()),
        )
    }
}
pub unsafe fn sift_agg_text_qual(p: NodeOpt<'_>, ri: NodeOpt<'_>) -> Result<bool, SiftError> {
    crate::plan::pb::gsets::text_qual_rs(p, ri)
}
pub unsafe fn sift_agg_compile_text(p: NodeOpt<'_>) -> Result<bool, SiftError> {
    crate::plan::pb::gsets::compile_text_rs(p)
}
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
pub unsafe fn sift_agg_series_seed(
    p: NodeOpt<'_>,
    l: NodeOpt<'_>,
    fn_: NodeOpt<'_>,
    lf: bool,
) -> Result<bool, SiftError> {
    jstar_fuse::series_plan(p, l, fn_, lf)
}
pub unsafe fn sift_agg_join_path_always_read_first(
    r: NodeOpt<'_>,
    p: NodeOpt<'_>,
    dr: *mut sift_abi::PgBitmapset,
    nb: bool,
) -> Result<bool, SiftError> {
    unsafe {
        crate::plan::pb::join_star::join_path_always_read_first_rs(
            PgRef::from_raw(r.as_ptr().cast()),
            PgRef::from_raw(p.as_ptr().cast()),
            sift_pg_base::pg::borrow::PgSet::from_raw(dr.cast()),
            nb,
        )
    }
}
pub unsafe fn sift_agg_join_dim_always_read(
    r: NodeOpt<'_>,
    o: NodeOpt<'_>,
    dr: *mut sift_abi::PgBitmapset,
) -> Result<bool, SiftError> {
    unsafe {
        crate::plan::pb::join_star::join_dim_always_read_rs(
            PgRef::from_raw(r.as_ptr().cast()),
            o,
            sift_pg_base::pg::borrow::PgSet::from_raw(dr.cast()),
        )
    }
}
