use crate::plan::pb::exports::*;
pub unsafe extern "C" fn sift_agg_lookups_guess(
    r: *mut sift_abi::PgNode,
    l: *mut sift_abi::HostRelOptInfo,
    at: *mut sift_abi::PgNode,
    lk: *mut sift_abi::PgNode,
    n: c_int,
    ir: f64,
) -> f64 {
    planner_entry(|| crate::plan::pb::cost_share::export_lookups_guess(r, l, at, lk, n, ir))
}
pub unsafe extern "C" fn sift_agg_cte_root(
    r: *mut sift_abi::PgNode,
    t: *mut sift_abi::PgNode,
) -> *mut sift_abi::PgNode {
    planner_entry(|| crate::plan::pb::cost_share::export_cte_root(r, t))
}
pub unsafe extern "C" fn sift_agg_base_lead_att(
    ri: u32,
    tb: bool,
    ix: *mut sift_abi::HostIndexOptInfo,
) -> i16 {
    planner_entry(|| crate::plan::pb::cost_share::base_lead_att(ri, tb, ix))
}
pub unsafe extern "C" fn sift_agg_join_key_share(
    r: *mut sift_abi::PgNode,
    f: *mut sift_abi::HostRelOptInfo,
    ld: i16,
    fv: *mut sift_abi::PgNode,
    dm: *mut sift_abi::HostRelOptInfo,
    dv: *mut sift_abi::PgNode,
    ks: *mut sift_abi::PgNode,
) -> f64 {
    let (share, keys) = planner_entry(|| {
        crate::plan::pb::cost_share::join_key_share_rs(r.cast(), f, ld, fv, dm, dv)
    });
    if !ks.is_null() {
        unsafe { *ks.cast::<f64>() = keys }
    }
    share
}
pub unsafe extern "C" fn sift_agg_off_key_sel(
    r: *mut sift_abi::PgNode,
    l: *mut sift_abi::HostRelOptInfo,
    ld: i16,
    cp: f64,
) -> f64 {
    planner_entry(|| crate::plan::pb::cost_share::off_key_sel_rs(r.cast(), l, ld, cp))
}
pub unsafe extern "C" fn sift_agg_card_leaf(
    ix: *mut sift_abi::HostIndexOptInfo,
    c: c_int,
) -> c_int {
    (planner_entry(|| crate::plan::pb::cost_share::export_card_leaf(ix, c))) as i32
}
pub unsafe extern "C" fn sift_agg_card_group_estimate(
    r: *mut sift_abi::PgNode,
    l: *mut sift_abi::HostRelOptInfo,
    ix: *mut sift_abi::HostIndexOptInfo,
    g: *mut sift_abi::PgNode,
    rw: f64,
) -> f64 {
    planner_entry(|| crate::plan::pb::cost_share::export_card_group_est(r, l, ix, g, rw))
}
pub unsafe extern "C" fn sift_agg_spec_ncols_read(s: *mut sift_abi::PgNode) -> c_int {
    (planner_entry(|| {
        crate::plan::pb::cost_scan::spec_ncols_read_rs(s.cast_const().cast()).map(i64::from)
    })) as i32
}
pub unsafe extern "C" fn sift_agg_quals_sel(
    r: *mut sift_abi::HostPlannerInfo,
    q: *mut sift_abi::PgList,
    vr: c_int,
) -> f64 {
    planner_entry(|| crate::plan::pb::cost_scan::quals_sel_rs(r, q.cast(), vr))
}
pub unsafe extern "C" fn sift_agg_aggs_row_cost(
    r: *mut sift_abi::PgNode,
    s: *mut sift_abi::PgNode,
) -> f64 {
    planner_entry(|| crate::plan::pb::cost_scan::aggs_row_cost_rs(r.cast(), s.cast_const().cast()))
}
pub unsafe extern "C" fn sift_agg_distinct_sort_cost(r: *mut sift_abi::PgNode, g: f64) -> f64 {
    planner_entry(|| crate::plan::pb::cost_scan::distinct_sort_cost_rs(r.cast(), g))
}
pub unsafe extern "C" fn sift_agg_open_cost(
    r: *mut sift_abi::PgNode,
    l: *mut sift_abi::HostRelOptInfo,
    s: *mut sift_abi::PgNode,
    ri: u32,
    tb: bool,
) -> f64 {
    planner_entry(|| {
        crate::plan::pb::cost_scan::open_cost_rs(r.cast(), l, s.cast_const().cast(), ri, tb)
    })
}
pub unsafe fn sift_agg_two_shared_savings(ap: *mut sift_abi::PgList) -> f64 {
    planner_entry(|| Ok(crate::plan::pb::cost_scan::two_shared_savings_rs(ap.cast())))
}
pub unsafe fn sift_agg_two_dim_cost(ap: *mut sift_abi::PgList) -> f64 {
    planner_entry(|| crate::plan::pb::cost_scan::two_dim_cost_rs(ap.cast()))
}
pub unsafe fn sift_agg_var_clustered(
    r: *mut sift_abi::HostPlannerInfo,
    v: *mut sift_abi::PgNode,
    ld: i16,
) -> f64 {
    planner_entry(|| crate::plan::pb::price::export_var_clustered(r.cast(), v, ld))
}
pub unsafe fn sift_agg_key_skew(
    r: *mut sift_abi::PgNode,
    l: *mut sift_abi::HostRelOptInfo,
    at: i16,
) -> f64 {
    planner_entry(|| crate::plan::pb::price::key_skew_or_excess(r.cast(), l, at, None))
}
pub unsafe fn sift_agg_sets_groups(
    p: *mut sift_abi::PgNode,
    g: *mut sift_abi::PgNode,
    rw: f64,
    uc: bool,
) -> f64 {
    planner_entry(|| crate::plan::pb::price::sets_groups_rs(p, g.cast(), rw, uc))
}
pub unsafe extern "C" fn sift_agg_reported_groups(
    p: *mut sift_abi::PgNode,
    g: *mut sift_abi::PgNode,
    gp: f64,
) -> f64 {
    planner_entry(|| crate::plan::pb::price::reported_groups_rs(p, g.cast(), gp))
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
pub unsafe extern "C" fn sift_agg_lead_heap_att(ix: *mut sift_abi::HostIndexOptInfo) -> i16 {
    (planner_entry(|| crate::plan::pb::price::lead_heap_att_rs(ix).map(i64::from))) as i16
}
pub unsafe extern "C" fn sift_agg_index_prune(
    r: *mut sift_abi::PgNode,
    l: *mut sift_abi::HostRelOptInfo,
    ix: *mut sift_abi::HostIndexOptInfo,
    cl: *mut sift_abi::PgNode,
) -> f64 {
    planner_entry(|| crate::plan::pb::price::index_prune_rs(r.cast(), l, ix, cl.cast()))
}
pub unsafe extern "C" fn sift_agg_parts_open_cost(
    b: f64,
    l: *mut sift_abi::HostRelOptInfo,
    ix: *mut sift_abi::HostIndexOptInfo,
    pt: f64,
) -> f64 {
    planner_entry(|| crate::plan::pb::price::parts_open_cost_rs(b, l, ix, pt))
}
pub unsafe extern "C" fn sift_agg_index_parts(ix: *mut sift_abi::HostIndexOptInfo) -> f64 {
    planner_entry(|| {
        crate::plan::pb::price::index_view(ix).map(crate::plan::pb::price::stats_parts)
    })
}
pub unsafe extern "C" fn sift_agg_in_lists_cost(
    ix: *mut sift_abi::HostIndexOptInfo,
    cl: *mut sift_abi::PgNode,
) -> f64 {
    planner_entry(|| crate::plan::pb::price_bytes::export_in_lists_cost(ix, cl))
}
pub unsafe extern "C" fn sift_agg_agg_cost(
    r: *mut sift_abi::PgNode,
    l: *mut sift_abi::HostRelOptInfo,
    ix: *mut sift_abi::HostIndexOptInfo,
    s: *mut sift_abi::PgNode,
    g: f64,
    st: *mut sift_abi::PgNode,
    tt: *mut sift_abi::PgNode,
) {
    let (start, total) = planner_entry(|| {
        crate::plan::pb::price_bytes::agg_cost_rs(r.cast(), l, ix, s.cast_const().cast(), g)
    });
    unsafe {
        *st.cast::<f64>() = start;
        *tt.cast::<f64>() = total;
    }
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
            let (open, total) =
                crate::plan::pb::price_bytes::scan_price_rs(r.cast(), l, ix, k, vq)?;
            *op.cast::<f64>() = open;
            *tt.cast::<f64>() = total;
            Ok(())
        })
    }
}
pub unsafe extern "C" fn sift_agg_native_read_cost(
    r: *mut sift_abi::PgNode,
    l: *mut sift_abi::HostRelOptInfo,
) -> f64 {
    planner_entry(|| crate::plan::pb::read_plan::export_native_read_cost(r, l))
}
pub unsafe extern "C" fn sift_agg_probe_run_cost(i: *mut sift_abi::PgNode) -> f64 {
    planner_entry(|| crate::plan::pb::read_plan::export_probe_run_cost(i))
}
pub unsafe extern "C" fn sift_agg_dim_cost(
    r: *mut sift_abi::PgNode,
    c: *mut sift_abi::PgNode,
    f: *mut sift_abi::HostRelOptInfo,
) -> f64 {
    planner_entry(|| crate::plan::pb::read_plan::export_dim_cost(r, c, f))
}
pub unsafe extern "C" fn sift_agg_read_cost(
    r: *mut sift_abi::PgNode,
    c: *mut sift_abi::PgNode,
    f: *mut sift_abi::HostRelOptInfo,
) -> f64 {
    planner_entry(|| crate::plan::pb::read_plan::export_read_cost(r, c, f))
}
pub unsafe extern "C" fn sift_agg_scope_join_cost(c: *mut sift_abi::PgNode, f: u32) -> f64 {
    planner_entry(|| crate::plan::pb::read_plan::export_scope_join_cost(c, f))
}
pub unsafe extern "C" fn cte_runs_agg_scan(s: *mut sift_abi::PgNode) -> bool {
    planner_entry(|| crate::plan::pb::cte::cte_runs_agg_scan_rs(s))
}
pub unsafe extern "C" fn cte_prepare_cte_variant(
    ps: *mut sift_abi::PgNode,
    ca: *mut sift_abi::PgNode,
    nm: *mut sift_abi::PgNode,
    hc: bool,
    md: bool,
    w: *mut sift_abi::PgNode,
    cxo: *mut sift_abi::PgNode,
) -> *mut sift_abi::PgNode {
    planner_entry(|| {
        crate::plan::pb::cte::cte_prepare_variant_rs(ps, ca.cast(), nm, hc, md, w, cxo.cast())
    })
}
pub unsafe extern "C" fn sift_cte_resolve_values_rtes(
    q: *mut sift_abi::PgNode,
    oq: *mut sift_abi::PgNode,
) -> *mut sift_abi::PgNode {
    planner_entry(|| crate::plan::pb::cte::resolve_values_rtes_rs(q, oq))
}
pub unsafe extern "C" fn sift_gset_having_safe(q: *mut sift_abi::PgNode) -> bool {
    planner_entry(|| crate::plan::pb::gsets::gset_having_safe_rs(q))
}
pub unsafe extern "C" fn sift_gset_strip_bounded_arith(
    q: *mut sift_abi::PgNode,
    n: *mut sift_abi::PgNode,
) -> *mut sift_abi::PgNode {
    planner_entry(|| crate::plan::pb::gsets::strip_bounded_arith_mut(n, q))
}
pub unsafe extern "C" fn sift_agg_index_advice(
    b: *mut sift_abi::PgNode,
    s: *mut sift_abi::PgNode,
) -> *mut sift_abi::PgNode {
    planner_entry(|| Ok(crate::plan::pb::gsets::index_advice_rs(b, s)?.cast()))
}
pub unsafe extern "C" fn sift_agg_scope_index_advice(
    p: *mut sift_abi::PgNode,
    d: *mut sift_abi::PgNode,
    f: i16,
    m: i16,
) {
    planner_entry(|| crate::plan::pb::gsets::scope_index_advice_rs(p, d, f, m))
}
pub unsafe extern "C" fn sift_agg_score_col(
    p: *mut sift_abi::PgNode,
    e: *mut sift_abi::PgNode,
    o: *mut sift_abi::PgNode,
) -> bool {
    (planner_entry(|| crate::plan::pb::gsets::export_score_col(p, e, o))) != 0
}
pub unsafe extern "C" fn sift_agg_reads_other_score(r: *mut sift_abi::PgNode, ri: u32) -> bool {
    planner_entry(|| crate::plan::pb::gsets::reads_other_score_rs(r.cast(), ri))
}
pub unsafe extern "C" fn sift_agg_source_group_path(
    r: *mut sift_abi::PgNode,
    ir: *mut sift_abi::PgNode,
    or_: *mut sift_abi::PgNode,
    s: *mut sift_abi::PgNode,
    ex: *mut sift_abi::PgNode,
    ge: *mut sift_abi::PgNode,
) {
    planner_entry(|| {
        crate::plan::pb::gsets::source_group_path_rs(
            r.cast(),
            ir.cast(),
            or_.cast(),
            s,
            ex,
            ge.cast(),
        )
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
    planner_entry(|| {
        crate::plan::pb::gsets::compile_aggregate_rs(
            crate::plan::pb::gsets::CompileAggregateRsArgs {
                root: r.cast(),
                input: l,
                output: o,
                index: ix,
                input_rel: ir.cast(),
                table: tb,
                extra: ex_,
                spec: sp,
                target_list: stl,
                expressions: ge,
            },
        )
    })
}
pub unsafe extern "C" fn sift_agg_text_qual(
    p: *mut sift_abi::PgNode,
    ri: *mut sift_abi::PgNode,
) -> bool {
    planner_entry(|| crate::plan::pb::gsets::text_qual_rs(p, ri))
}
pub unsafe extern "C" fn sift_agg_compile_text(p: *mut sift_abi::PgNode) -> bool {
    planner_entry(|| crate::plan::pb::gsets::compile_text_rs(p))
}
pub unsafe extern "C" fn sift_agg_star_fit_push(
    x: *mut sift_abi::PgNode,
    d: *mut sift_abi::PgNode,
    k: c_int,
    o: *mut sift_abi::PgNode,
) -> bool {
    planner_entry(|| crate::plan::pb::join_star::star_fit_push_rs(x, d, k, ptr::null(), o))
}
pub unsafe extern "C" fn sift_agg_star_scan_keys(
    r: *mut sift_abi::handles::SiftAggStarRun,
    ix: *mut sift_abi::HostRel,
    ks: *mut sift_abi::handles::ScanKeyData,
    nk: c_int,
    im: u32,
    n: *mut i32,
) -> *mut sift_abi::handles::ScanKeyData {
    planner_entry(|| {
        crate::plan::pb::join_star::export_star_scan_keys(
            r.cast(),
            ix.cast(),
            ks.cast(),
            n.cast(),
            im,
            nk,
        )
        .map(|p| p.cast())
    })
}
pub unsafe extern "C" fn sift_agg_series_rte(
    r: *mut sift_abi::PgNode,
    f: *mut sift_abi::HostRelOptInfo,
    l: *mut sift_abi::HostRelOptInfo,
    fn_: *mut sift_abi::PgNode,
) -> bool {
    planner_entry(|| crate::plan::pb::join_star::series_rte_rs(r.cast(), f, l, fn_.cast()))
}
pub unsafe extern "C" fn sift_agg_series_seed(
    p: *mut sift_abi::PgNode,
    l: *mut sift_abi::PgNode,
    fn_: *mut sift_abi::PgNode,
    lf: bool,
) -> bool {
    (planner_entry(|| crate::plan::pb::join_star::export_series_seed(p, l, fn_, lf))) != 0
}
pub unsafe extern "C" fn sift_agg_series_column(
    p: *mut sift_abi::PgNode,
    v: *mut sift_abi::PgNode,
    o: *mut sift_abi::PgNode,
) -> bool {
    let mut request = crate::plan::pb::backend::jstar_fuse::SeriesColumn {
        plan: p,
        variable: v,
        output: o,
        ..Default::default()
    };
    planner_entry(|| request.execute());
    request.found != 0
}
pub unsafe extern "C" fn sift_agg_series_quals(sh: *mut sift_abi::PgNode) -> bool {
    let mut request = crate::plan::pb::backend::jstar_fuse::join_inputs::ElementColumn {
        shape: sh,
        ..Default::default()
    };
    planner_entry(|| request.execute());
    request.found != 0
}
pub unsafe extern "C" fn sift_agg_semi_paths(
    r: *mut sift_abi::HostPlannerInfo,
    j: *mut sift_abi::HostRelOptInfo,
    o: *mut sift_abi::HostRelOptInfo,
    i: *mut sift_abi::HostRelOptInfo,
    jt: u32,
    ex: *mut sift_abi::handles::JoinPathExtraData,
) {
    planner_entry(|| {
        crate::plan::pb::join_star::semi_paths_rs(
            r.cast(),
            j.cast(),
            o,
            i,
            u64::from(jt),
            ex.cast(),
        )
    })
}
pub unsafe fn sift_agg_join_rel_raises(
    r: *mut sift_abi::PgNode,
    l: *mut sift_abi::HostRelOptInfo,
    rl: *mut sift_abi::PgBitmapset,
) -> bool {
    planner_entry(|| crate::plan::pb::join_star::join_rel_raises_rs(r.cast(), l, rl))
}
pub unsafe fn sift_agg_join_eclasses_raise(
    r: *mut sift_abi::PgNode,
    rl: *mut sift_abi::PgBitmapset,
) -> bool {
    (planner_entry(|| {
        crate::plan::pb::join_star::join_eclasses_raise_rs(r.cast(), rl).map(u64::from)
    })) != 0
}
pub unsafe fn sift_agg_join_dim_quals_raise(
    r: *mut sift_abi::PgNode,
    rl: *mut sift_abi::PgBitmapset,
) -> bool {
    (planner_entry(|| {
        crate::plan::pb::join_star::join_dim_quals_raise_rs(r.cast(), rl).map(u64::from)
    })) != 0
}
pub unsafe extern "C" fn sift_agg_join_path_always_read_first(
    r: *mut sift_abi::PgNode,
    p: *mut sift_abi::PgNode,
    dr: *mut sift_abi::PgBitmapset,
    nb: bool,
) -> bool {
    planner_entry(|| {
        crate::plan::pb::join_star::join_path_always_read_first_rs(r.cast(), p, dr, nb)
    })
}
pub unsafe extern "C" fn sift_agg_join_dim_always_read(
    r: *mut sift_abi::PgNode,
    o: *mut sift_abi::PgNode,
    dr: *mut sift_abi::PgBitmapset,
) -> bool {
    (planner_entry(|| {
        crate::plan::pb::join_star::join_dim_always_read_rs(r.cast(), o, dr).map(u64::from)
    })) != 0
}
#[unsafe(no_mangle)]
pub static sift_fn_tbl_4_part2: sift_pg_base::FnTable<5> = sift_pg_base::FnTable([
    sift_agg_off_key_sel as *const (),
    sift_agg_spec_ncols_read as *const (),
    sift_agg_in_lists_cost as *const (),
    sift_agg_probe_run_cost as *const (),
    sift_agg_read_cost as *const (),
]);
