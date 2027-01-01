use crate::plan::pb::exports::*;
pub unsafe extern "C" fn sift_agg_base_lead_att(ri: u32, tb: bool, ix: *mut sift_abi::HostIndexOptInfo) -> i16 {
    planner_entry(|| crate::plan::pb::cost_share::base_lead_att(ri, tb, ix))
}
pub unsafe fn sift_agg_join_key_share(
    r: *mut sift_abi::PgNode,
    f: *mut sift_abi::HostRelOptInfo,
    ld: i16,
    fv: *mut sift_abi::PgNode,
    dm: *mut sift_abi::HostRelOptInfo,
    dv: *mut sift_abi::PgNode,
    ks: *mut sift_abi::PgNode,
) -> f64 {
    let (share, keys) = planner_entry(|| crate::plan::pb::cost_share::join_key_share_rs(r.cast(), f, ld, fv, dm, dv));
    if !ks.is_null() {
        unsafe { core::ptr::write_unaligned(ks.cast::<f64>(), keys) }
    }
    share
}
pub unsafe extern "C" fn sift_agg_card_leaf(ix: *mut sift_abi::HostIndexOptInfo, c: c_int) -> c_int {
    planner_entry(|| crate::plan::pb::cost::card_leaf_rs(ix, c))
}
pub unsafe extern "C" fn sift_agg_quals_sel(
    r: *mut sift_abi::HostPlannerInfo,
    q: *mut sift_abi::PgList,
    vr: c_int,
) -> f64 {
    planner_entry(|| crate::plan::pb::cost_scan::quals_sel_rs(r, q.cast(), vr))
}
pub fn sift_agg_distinct_sort_cost(r: *mut sift_abi::PgNode, g: f64) -> Result<f64, sift_host::SiftError> {
    crate::plan::pb::cost_scan::distinct_sort_cost_rs(r.cast(), g)
}
pub unsafe extern "C" fn sift_agg_open_cost(
    r: *mut sift_abi::PgNode,
    l: *mut sift_abi::HostRelOptInfo,
    s: *mut sift_abi::PgNode,
    ri: u32,
    tb: bool,
) -> f64 {
    planner_entry(|| crate::plan::pb::cost_scan::open_cost_rs(r.cast(), l, s.cast_const().cast(), ri, tb))
}
pub unsafe extern "C" fn sift_agg_clause_prune(
    r: *mut sift_abi::HostPlannerInfo,
    cl: *mut sift_abi::PgList,
    ld: i16,
) -> f64 {
    planner_entry(|| crate::plan::pb::price::clause_prune_rs(r, cl.cast(), ld))
}
pub unsafe extern "C" fn sift_agg_table_prune(
    r: *mut sift_abi::HostPlannerInfo,
    ri: u32,
    cl: *mut sift_abi::PgList,
    ld: i16,
) -> f64 {
    planner_entry(|| crate::plan::pb::price::table_prune_rs(r, ri, cl.cast(), ld))
}
pub unsafe extern "C" fn sift_agg_in_lists_cost(ix: *mut sift_abi::HostIndexOptInfo, cl: *mut sift_abi::PgNode) -> f64 {
    planner_entry(|| crate::plan::pb::price_bytes::export_in_lists_cost(ix, cl))
}
pub unsafe fn sift_agg_agg_cost(
    r: *mut sift_abi::PgNode,
    l: *mut sift_abi::HostRelOptInfo,
    ix: *mut sift_abi::HostIndexOptInfo,
    s: *mut sift_abi::PgNode,
    g: f64,
    st: *mut sift_abi::PgNode,
    tt: *mut sift_abi::PgNode,
) -> Result<(), sift_host::SiftError> {
    let (start, total) = (|| crate::plan::pb::price_bytes::agg_cost_rs(r.cast(), l, ix, s.cast_const().cast(), g))()?;
    unsafe {
        if !st.is_null() {
            core::ptr::write_unaligned(st.cast::<f64>(), start);
        }
        if !tt.is_null() {
            core::ptr::write_unaligned(tt.cast::<f64>(), total);
        }
    }
    Ok(())
}
pub unsafe extern "C" fn sift_agg_scan_price(
    r: *mut sift_abi::PgNode,
    l: *mut sift_abi::HostRelOptInfo,
    ix: *mut sift_abi::HostIndexOptInfo,
    k: i16,
    vq: *mut sift_abi::PgNode,
    op: *mut sift_abi::PgNode,
    tt: *mut sift_abi::PgNode,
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
pub unsafe extern "C" fn sift_agg_dim_cost(
    r: *mut sift_abi::PgNode,
    c: *mut sift_abi::PgNode,
    f: *mut sift_abi::HostRelOptInfo,
) -> f64 {
    planner_entry(|| crate::plan::pb::read_plan::export_dim_cost(r, c, f))
}
pub unsafe extern "C" fn cte_runs_agg_scan(s: *mut sift_abi::PgNode) -> bool {
    planner_entry(|| {
        crate::plan::pb::cte::cte_runs_agg_scan_rs(unsafe { sift_pg_base::pg::borrow::PgRef::from_raw(s) })
    })
}
pub unsafe extern "C" fn sift_agg_index_advice(
    b: *mut sift_abi::PgNode,
    s: *mut sift_abi::PgNode,
) -> *mut sift_abi::PgNode {
    planner_entry(|| unsafe {
        let Some(sp) = s.cast::<sift_pg_agg_abi::agg::CSiftAggSpec>().as_ref() else {
            return Ok(core::ptr::null_mut());
        };
        let Some(sql) = crate::plan::pb::gsets::index_advice_rs(sift_pg_base::pg::borrow::PgRef::from_raw(b), sp)?
        else {
            return Ok(core::ptr::null_mut());
        };
        Ok(crate::plan::pb::pg_pstrdup(&sql)?.cast())
    })
}
pub unsafe extern "C" fn sift_agg_compile_aggregate(
    r: *mut sift_abi::PgNode,
    l: *mut sift_abi::PgNode,
    o: *mut sift_abi::PgNode,
    ix: *mut sift_abi::PgNode,
    ir: *mut sift_abi::PgNode,
    tb: *mut sift_abi::PgNode,
    ex_: *mut sift_abi::PgNode,
    sp: *mut sift_abi::PgNode,
    stl: *mut sift_abi::PgNode,
    ge: *mut sift_abi::PgNode,
) -> bool {
    planner_entry(|| unsafe {
        let mut tl = None;
        let mut exprs = sift_pg_base::pg::borrow::PgListRef::NIL;
        let ok = crate::plan::pb::gsets::compile_aggregate_rs(
            sift_pg_base::pg::borrow::PgRef::from_raw(r.cast()),
            sift_pg_base::pg::borrow::PgRef::from_raw(l.cast()),
            sift_pg_base::pg::borrow::PgRef::from_raw(o.cast()),
            sift_pg_base::pg::borrow::PgRef::from_raw(ix),
            sift_pg_base::pg::borrow::PgRef::from_raw(ir.cast()),
            sift_pg_base::pg::borrow::PgRef::from_raw(tb),
            sift_pg_base::pg::borrow::PgRef::from_raw(ex_),
            sift_pg_base::pg::borrow::PgRef::from_raw(sp),
            &mut tl,
            &mut exprs,
        )?;
        *ge.cast::<*mut sift_abi::PgList>() = exprs.as_ptr().cast();
        if ok {
            *stl.cast::<*mut sift_abi::PgNode>() =
                tl.map_or(core::ptr::null_mut(), sift_pg_base::pg::borrow::PgRef::as_ptr);
        }
        Ok(ok)
    })
}
pub unsafe extern "C" fn sift_agg_star_fit_push(
    x: *mut sift_abi::PgNode,
    d: *mut sift_abi::PgNode,
    k: c_int,
    o: *mut sift_abi::PgNode,
) -> bool {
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
    ks: *mut sift_pg_sys::pg::ScanKeyData,
    nk: c_int,
    im: u32,
    n: *mut i32,
) -> *mut sift_pg_sys::pg::ScanKeyData {
    planner_entry(|| unsafe {
        let out = crate::plan::pb::backend::jstar_fuse::star_keys(
            sift_pg_base::pg::borrow::PgRef::from_raw(r.cast()),
            sift_pg_base::pg::borrow::PgRef::from_raw(ix.cast()),
            sift_pg_base::pg::borrow::PgRef::from_raw(ks),
            sift_pg_base::pg::borrow::PgRef::from_raw(n),
            im.into(),
            nk.into(),
        )?;
        Ok(out.map_or(core::ptr::null_mut(), sift_pg_base::pg::borrow::PgRef::as_ptr))
    })
}
pub unsafe fn sift_agg_series_column(
    p: *mut sift_abi::PgNode,
    v: *mut sift_abi::PgNode,
    o: *mut sift_abi::PgNode,
) -> Result<bool, sift_host::SiftError> {
    Ok(crate::plan::pb::backend::jstar_fuse::series_column(p, v, o))
}
pub unsafe fn sift_agg_series_quals(sh: *mut sift_abi::PgNode) -> Result<bool, sift_host::SiftError> {
    crate::plan::pb::backend::jstar_fuse::join_inputs::element_column(unsafe {
        sift_pg_base::pg::borrow::PgRef::from_raw(sh)
    })
}
pub unsafe extern "C" fn sift_agg_semi_paths(
    r: *mut sift_abi::HostPlannerInfo,
    j: *mut sift_abi::HostRelOptInfo,
    o: *mut sift_abi::HostRelOptInfo,
    i: *mut sift_abi::HostRelOptInfo,
    jt: u32,
    ex: *mut sift_pg_sys::pg::JoinPathExtraData,
) {
    planner_entry(|| unsafe {
        crate::plan::pb::join_star::semi_paths_rs(
            sift_pg_base::pg::borrow::PgRef::from_raw(r.cast()),
            sift_pg_base::pg::borrow::PgRef::from_raw(j.cast()),
            sift_pg_base::pg::borrow::PgRef::from_raw(o.cast()),
            sift_pg_base::pg::borrow::PgRef::from_raw(i.cast()),
            u64::from(jt),
            sift_pg_base::pg::borrow::PgRef::from_raw(ex.cast()),
        )
    })
}
pub unsafe fn sift_agg_cte_root(
    r: *mut sift_abi::PgNode,
    t: *mut sift_abi::PgNode,
) -> Result<*mut sift_abi::PgNode, sift_host::SiftError> {
    crate::plan::pb::cost_share::export_cte_root(r, t)
}
pub unsafe fn sift_agg_card_group_estimate(
    r: *mut sift_abi::PgNode,
    l: *mut sift_abi::HostRelOptInfo,
    ix: *mut sift_abi::HostIndexOptInfo,
    g: *mut sift_abi::PgNode,
    rw: f64,
) -> Result<f64, sift_host::SiftError> {
    crate::plan::pb::cost::card_group_estimate_rs(r.cast(), l, ix, g.cast(), rw)
}
pub unsafe fn sift_agg_aggs_row_cost(
    r: *mut sift_abi::PgNode,
    s: *mut sift_abi::PgNode,
) -> Result<f64, sift_host::SiftError> {
    crate::plan::pb::cost_scan::aggs_row_cost_rs(r.cast(), s.cast_const().cast())
}
pub unsafe fn sift_agg_two_shared_savings(ap: *mut sift_abi::PgList) -> f64 {
    planner_entry(|| Ok(crate::plan::pb::cost_scan::two_shared_savings_rs(ap.cast())))
}
pub unsafe fn sift_agg_two_dim_cost(ap: *mut sift_abi::PgList) -> f64 {
    planner_entry(|| {
        crate::plan::pb::cost_scan::two_dim_cost_rs(unsafe { sift_pg_base::pg::borrow::PgListRef::from_raw(ap.cast()) })
    })
}
pub unsafe fn sift_agg_var_clustered(r: *mut sift_abi::HostPlannerInfo, v: *mut sift_abi::PgNode, ld: i16) -> f64 {
    planner_entry(|| crate::plan::pb::price::export_var_clustered(r.cast(), v, ld))
}
pub unsafe fn sift_agg_key_skew(r: *mut sift_abi::PgNode, l: *mut sift_abi::HostRelOptInfo, at: i16) -> f64 {
    planner_entry(|| crate::plan::pb::price::key_skew_or_excess(r.cast(), l, at, None))
}
pub unsafe fn sift_agg_reported_groups(
    p: *mut sift_abi::PgNode,
    g: *mut sift_abi::PgNode,
    gp: f64,
) -> Result<f64, sift_host::SiftError> {
    crate::plan::pb::price::reported_groups_rs(p, g.cast(), gp)
}
pub unsafe fn sift_agg_lead_heap_att(ix: *mut sift_abi::HostIndexOptInfo) -> Result<i16, sift_host::SiftError> {
    Ok(((crate::plan::pb::price::lead_heap_att_rs(ix).map(i64::from))?) as i16)
}
pub unsafe fn sift_agg_index_prune(
    r: *mut sift_abi::PgNode,
    l: *mut sift_abi::HostRelOptInfo,
    ix: *mut sift_abi::HostIndexOptInfo,
    cl: *mut sift_abi::PgNode,
) -> Result<f64, sift_host::SiftError> {
    crate::plan::pb::price::index_prune_rs(r.cast(), l, ix, cl.cast())
}
pub unsafe fn sift_agg_parts_open_cost(
    b: f64,
    l: *mut sift_abi::HostRelOptInfo,
    ix: *mut sift_abi::HostIndexOptInfo,
    pt: f64,
) -> Result<f64, sift_host::SiftError> {
    crate::plan::pb::price::parts_open_cost_rs(b, l, ix, pt)
}
pub unsafe fn sift_agg_index_parts(ix: *mut sift_abi::HostIndexOptInfo) -> Result<f64, sift_host::SiftError> {
    crate::plan::pb::price::index_view(ix).map(crate::plan::pb::price::stats_parts)
}
pub unsafe fn sift_agg_scope_join_cost(c: *mut sift_abi::PgNode, f: u32) -> Result<f64, sift_host::SiftError> {
    crate::plan::pb::read_plan::export_scope_join_cost(c, f)
}
pub unsafe fn sift_cte_resolve_values_rtes(
    q: *mut sift_abi::PgNode,
    oq: *mut sift_abi::PgNode,
) -> Result<*mut sift_abi::PgNode, sift_host::SiftError> {
    let out = unsafe {
        crate::plan::pb::cte::resolve_values_rtes_rs(
            sift_pg_base::pg::borrow::PgRef::from_raw(q.cast()),
            sift_pg_base::pg::borrow::PgListRef::from_raw(oq.cast()),
        )?
    };
    Ok(out.map_or(core::ptr::null_mut(), |r| r.as_ptr().cast()))
}
pub unsafe fn sift_gset_having_safe(q: *mut sift_abi::PgNode) -> Result<bool, sift_host::SiftError> {
    crate::plan::pb::gsets::gset_having_safe_rs(unsafe { sift_pg_base::pg::borrow::PgRef::from_raw(q.cast()) })
}
pub unsafe fn sift_gset_strip_bounded_arith(
    q: *mut sift_abi::PgNode,
    n: *mut sift_abi::PgNode,
) -> Result<*mut sift_abi::PgNode, sift_host::SiftError> {
    let out = unsafe {
        crate::plan::pb::gsets::strip_bounded_arith_mut(
            sift_pg_base::pg::borrow::PgRef::from_raw(n.cast()),
            sift_pg_base::pg::borrow::PgRef::from_raw(q),
        )?
    };
    Ok(out.map_or(core::ptr::null_mut(), |r| r.as_ptr().cast()))
}
pub unsafe fn sift_agg_scope_index_advice(
    p: *mut sift_abi::PgNode,
    d: *mut sift_abi::PgNode,
    f: i16,
    m: i16,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        crate::plan::pb::gsets::scope_index_advice_rs(
            sift_pg_base::pg::borrow::PgRef::from_raw(p),
            sift_pg_base::pg::borrow::PgRef::from_raw(d.cast()),
            f,
            m,
        )
    }
}
pub unsafe fn sift_agg_score_col(
    p: *mut sift_abi::PgNode,
    e: *mut sift_abi::PgNode,
    o: *mut sift_abi::PgNode,
) -> Result<bool, sift_host::SiftError> {
    Ok(unsafe {
        crate::plan::pb::gsets::export_score_col(
            sift_pg_base::pg::borrow::PgRef::from_raw(p),
            sift_pg_base::pg::borrow::PgRef::from_raw(e),
            sift_pg_base::pg::borrow::PgRef::from_raw(o),
        )?
    } != 0)
}
pub unsafe fn sift_agg_reads_other_score(r: *mut sift_abi::PgNode, ri: u32) -> Result<bool, sift_host::SiftError> {
    crate::plan::pb::gsets::reads_other_score_rs(unsafe { sift_pg_base::pg::borrow::PgRef::from_raw(r.cast()) }, ri)
}
pub unsafe fn sift_agg_source_group_path(
    r: *mut sift_abi::PgNode,
    ir: *mut sift_abi::PgNode,
    or_: *mut sift_abi::PgNode,
    s: *mut sift_abi::PgNode,
    ex: *mut sift_abi::PgNode,
    ge: *mut sift_abi::PgNode,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        crate::plan::pb::gsets::source_group_path_rs(
            sift_pg_base::pg::borrow::PgRef::from_raw(r.cast()),
            sift_pg_base::pg::borrow::PgRef::from_raw(ir.cast()),
            sift_pg_base::pg::borrow::PgRef::from_raw(or_.cast()),
            sift_pg_base::pg::borrow::PgRef::from_raw(s),
            sift_pg_base::pg::borrow::PgRef::from_raw(ex),
            sift_pg_base::pg::borrow::PgListRef::from_raw(ge.cast()),
        )
    }
}
pub unsafe fn sift_agg_text_qual(
    p: *mut sift_abi::PgNode,
    ri: *mut sift_abi::PgNode,
) -> Result<bool, sift_host::SiftError> {
    unsafe {
        crate::plan::pb::gsets::text_qual_rs(
            sift_pg_base::pg::borrow::PgRef::from_raw(p),
            sift_pg_base::pg::borrow::PgRef::from_raw(ri),
        )
    }
}
pub unsafe fn sift_agg_compile_text(p: *mut sift_abi::PgNode) -> Result<bool, sift_host::SiftError> {
    crate::plan::pb::gsets::compile_text_rs(unsafe { sift_pg_base::pg::borrow::PgRef::from_raw(p) })
}
pub unsafe fn sift_agg_series_rte(
    r: *mut sift_abi::PgNode,
    f: *mut sift_abi::HostRelOptInfo,
    l: *mut sift_abi::HostRelOptInfo,
    fn_: *mut sift_abi::PgNode,
) -> Result<bool, sift_host::SiftError> {
    unsafe {
        match crate::plan::pb::join_star::series_rte_rs(
            sift_pg_base::pg::borrow::PgRef::from_raw(r.cast()),
            sift_pg_base::pg::borrow::PgRef::from_raw(f.cast()),
            sift_pg_base::pg::borrow::PgRef::from_raw(l.cast()),
        )? {
            Some(node) => {
                *fn_.cast::<*const sift_abi::PgNode>() = node.as_ptr().cast_const().cast();
                Ok(true)
            }
            None => Ok(false),
        }
    }
}
pub unsafe fn sift_agg_series_seed(
    p: *mut sift_abi::PgNode,
    l: *mut sift_abi::PgNode,
    fn_: *mut sift_abi::PgNode,
    lf: bool,
) -> Result<bool, sift_host::SiftError> {
    unsafe {
        crate::plan::pb::backend::jstar_fuse::series_plan(
            sift_pg_base::pg::borrow::PgRef::from_raw(p),
            sift_pg_base::pg::borrow::PgRef::from_raw(l),
            sift_pg_base::pg::borrow::PgRef::from_raw(fn_),
            lf,
        )
    }
}
pub unsafe fn sift_agg_join_path_always_read_first(
    r: *mut sift_abi::PgNode,
    p: *mut sift_abi::PgNode,
    dr: *mut sift_abi::PgBitmapset,
    nb: bool,
) -> Result<bool, sift_host::SiftError> {
    unsafe {
        crate::plan::pb::join_star::join_path_always_read_first_rs(
            sift_pg_base::pg::borrow::PgRef::from_raw(r.cast()),
            sift_pg_base::pg::borrow::PgRef::from_raw(p.cast()),
            sift_pg_base::pg::borrow::PgSet::from_raw(dr.cast()),
            nb,
        )
    }
}
pub unsafe fn sift_agg_join_dim_always_read(
    r: *mut sift_abi::PgNode,
    o: *mut sift_abi::PgNode,
    dr: *mut sift_abi::PgBitmapset,
) -> Result<bool, sift_host::SiftError> {
    unsafe {
        crate::plan::pb::join_star::join_dim_always_read_rs(
            sift_pg_base::pg::borrow::PgRef::from_raw(r.cast()),
            sift_pg_base::pg::borrow::PgRef::from_raw(o),
            sift_pg_base::pg::borrow::PgSet::from_raw(dr.cast()),
        )
    }
}
