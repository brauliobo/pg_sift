use super::*;

pub unsafe extern "C" fn sift_agg_lookups_guess(
    r: *mut c_void,
    l: *mut sift_abi::HostRelOptInfo,
    at: *mut c_void,
    lk: *mut c_void,
    n: c_int,
    ir: f64,
) -> f64 {
    unsafe {
        planner_entry(|| crate::plan::pb::cost_share::export_lookups_guess(r, l, at, lk, n, ir))
    }
}

pub unsafe extern "C" fn sift_agg_cte_root(r: *mut c_void, t: *mut c_void) -> *mut c_void {
    unsafe { planner_entry(|| crate::plan::pb::cost_share::export_cte_root(r, t)) }
}

pub unsafe extern "C" fn sift_agg_base_lead_att(
    ri: u32,
    tb: bool,
    ix: *mut sift_abi::HostIndexOptInfo,
) -> i16 {
    unsafe { planner_entry(|| crate::plan::pb::cost_share::base_lead_att(ri, tb, ix)) }
}

pub unsafe extern "C" fn sift_agg_join_key_share(
    r: *mut c_void,
    f: *mut sift_abi::HostRelOptInfo,
    ld: i16,
    fv: *mut c_void,
    dm: *mut sift_abi::HostRelOptInfo,
    dv: *mut c_void,
    ks: *mut c_void,
) -> f64 {
    let (share, keys) = unsafe {
        planner_entry(|| {
            crate::plan::pb::cost_share::join_key_share_rs(r.cast(), f, ld, fv, dm, dv)
        })
    };
    if !ks.is_null() {
        unsafe { *ks.cast::<f64>() = keys }
    }
    share
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_off_key_sel(
    r: *mut c_void,
    l: *mut sift_abi::HostRelOptInfo,
    ld: i16,
    cp: f64,
) -> f64 {
    unsafe { planner_entry(|| crate::plan::pb::cost_share::off_key_sel_rs(r.cast(), l, ld, cp)) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_card_leaf(
    ix: *mut sift_abi::HostIndexOptInfo,
    c: c_int,
) -> c_int {
    (unsafe { planner_entry(|| crate::plan::pb::cost_share::export_card_leaf(ix, c)) }) as c_int
}

pub unsafe extern "C" fn sift_agg_card_group_estimate(
    r: *mut c_void,
    l: *mut sift_abi::HostRelOptInfo,
    ix: *mut sift_abi::HostIndexOptInfo,
    g: *mut c_void,
    rw: f64,
) -> f64 {
    unsafe { planner_entry(|| crate::plan::pb::cost_share::export_card_group_est(r, l, ix, g, rw)) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_spec_ncols_read(s: *mut c_void) -> c_int {
    (unsafe { planner_entry(|| crate::plan::pb::cost_scan::spec_ncols_read_rs(s).map(i64::from)) })
        as c_int
}

pub unsafe extern "C" fn sift_agg_quals_sel(
    r: *mut sift_abi::HostPlannerInfo,
    q: *mut c_void,
    vr: c_int,
) -> f64 {
    unsafe { planner_entry(|| crate::plan::pb::cost_scan::quals_sel_rs(r, q.cast(), vr)) }
}

pub unsafe extern "C" fn sift_agg_aggs_row_cost(r: *mut c_void, s: *mut c_void) -> f64 {
    unsafe { planner_entry(|| crate::plan::pb::cost_scan::aggs_row_cost_rs(r.cast(), s)) }
}

pub unsafe extern "C" fn sift_agg_distinct_sort_cost(r: *mut c_void, g: f64) -> f64 {
    unsafe { planner_entry(|| crate::plan::pb::cost_scan::distinct_sort_cost_rs(r.cast(), g)) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_open_cost(
    r: *mut c_void,
    l: *mut sift_abi::HostRelOptInfo,
    s: *mut c_void,
    ri: u32,
    tb: bool,
) -> f64 {
    unsafe { planner_entry(|| crate::plan::pb::cost_scan::open_cost_rs(r.cast(), l, s, ri, tb)) }
}

pub unsafe extern "C" fn sift_agg_two_shared_savings(ap: *mut c_void) -> f64 {
    unsafe { planner_entry(|| Ok(crate::plan::pb::cost_scan::two_shared_savings_rs(ap.cast()))) }
}

pub unsafe extern "C" fn sift_agg_two_dim_cost(ap: *mut c_void) -> f64 {
    unsafe { planner_entry(|| crate::plan::pb::cost_scan::two_dim_cost_rs(ap.cast())) }
}

pub unsafe extern "C" fn sift_agg_var_clustered(r: *mut c_void, v: *mut c_void, ld: i16) -> f64 {
    unsafe { planner_entry(|| crate::plan::pb::price::export_var_clustered(r, v, ld)) }
}

pub unsafe extern "C" fn sift_agg_key_skew(
    r: *mut c_void,
    l: *mut sift_abi::HostRelOptInfo,
    at: i16,
) -> f64 {
    unsafe { planner_entry(|| crate::plan::pb::price::key_skew_or_excess(r.cast(), l, at, None)) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_key_top_excess(
    r: *mut c_void,
    l: *mut sift_abi::HostRelOptInfo,
    at: i16,
    k: f64,
    sh: f64,
) -> f64 {
    unsafe {
        planner_entry(|| crate::plan::pb::price::key_skew_or_excess(r.cast(), l, at, Some((k, sh))))
    }
}

pub unsafe extern "C" fn sift_agg_sets_groups(
    p: *mut c_void,
    g: *mut c_void,
    rw: f64,
    uc: bool,
) -> f64 {
    unsafe { planner_entry(|| crate::plan::pb::price::sets_groups_rs(p, g.cast(), rw, uc)) }
}

pub unsafe extern "C" fn sift_agg_reported_groups(p: *mut c_void, g: *mut c_void, gp: f64) -> f64 {
    unsafe { planner_entry(|| crate::plan::pb::price::reported_groups_rs(p, g.cast(), gp)) }
}

pub unsafe extern "C" fn sift_agg_clause_prune(
    r: *mut sift_abi::HostPlannerInfo,
    cl: *mut c_void,
    ld: i16,
) -> f64 {
    unsafe { planner_entry(|| crate::plan::pb::price::clause_prune_rs(r, cl.cast(), ld)) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_table_prune(
    r: *mut sift_abi::HostPlannerInfo,
    ri: u32,
    cl: *mut c_void,
    ld: i16,
) -> f64 {
    unsafe { planner_entry(|| crate::plan::pb::price::table_prune_rs(r, ri, cl.cast(), ld)) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_lead_heap_att(ix: *mut sift_abi::HostIndexOptInfo) -> i16 {
    (unsafe { planner_entry(|| crate::plan::pb::price::lead_heap_att_rs(ix).map(i64::from)) })
        as i16
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_index_prune(
    r: *mut c_void,
    l: *mut sift_abi::HostRelOptInfo,
    ix: *mut sift_abi::HostIndexOptInfo,
    cl: *mut c_void,
) -> f64 {
    unsafe { planner_entry(|| crate::plan::pb::price::index_prune_rs(r.cast(), l, ix, cl.cast())) }
}

pub unsafe extern "C" fn sift_agg_parts_open_cost(
    b: f64,
    l: *mut sift_abi::HostRelOptInfo,
    ix: *mut sift_abi::HostIndexOptInfo,
    pt: f64,
) -> f64 {
    unsafe { planner_entry(|| crate::plan::pb::price::parts_open_cost_rs(b, l, ix, pt)) }
}

pub unsafe extern "C" fn sift_agg_index_parts(ix: *mut sift_abi::HostIndexOptInfo) -> f64 {
    unsafe {
        planner_entry(|| {
            crate::plan::pb::price::index_view(ix).map(crate::plan::pb::price::stats_parts)
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_in_lists_cost(
    ix: *mut sift_abi::HostIndexOptInfo,
    cl: *mut c_void,
) -> f64 {
    unsafe { planner_entry(|| crate::plan::pb::price_bytes::export_in_lists_cost(ix, cl)) }
}

pub unsafe extern "C" fn sift_agg_agg_cost(
    r: *mut c_void,
    l: *mut sift_abi::HostRelOptInfo,
    ix: *mut sift_abi::HostIndexOptInfo,
    s: *mut c_void,
    g: f64,
    st: *mut c_void,
    tt: *mut c_void,
) {
    let (start, total) = unsafe {
        planner_entry(|| crate::plan::pb::price_bytes::agg_cost_rs(r.cast(), l, ix, s, g))
    };
    unsafe {
        *st.cast::<f64>() = start;
        *tt.cast::<f64>() = total;
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_scan_price(
    r: *mut c_void,
    l: *mut sift_abi::HostRelOptInfo,
    ix: *mut sift_abi::HostIndexOptInfo,
    k: i16,
    vq: *mut c_void,
    op: *mut c_void,
    tt: *mut c_void,
) {
    // SAFETY: the caller supplies writable open and total cost slots.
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

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_rel_read_cost(l: *mut sift_abi::HostRelOptInfo) -> f64 {
    unsafe { planner_entry(|| crate::plan::pb::read_plan::export_rel_read_cost(l)) }
}

pub unsafe extern "C" fn sift_agg_native_read_cost(
    r: *mut c_void,
    l: *mut sift_abi::HostRelOptInfo,
) -> f64 {
    unsafe { planner_entry(|| crate::plan::pb::read_plan::export_native_read_cost(r, l)) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_probe_run_cost(i: *mut c_void) -> f64 {
    unsafe { planner_entry(|| crate::plan::pb::read_plan::export_probe_run_cost(i)) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_dim_cost(
    r: *mut c_void,
    c: *mut c_void,
    f: *mut sift_abi::HostRelOptInfo,
) -> f64 {
    unsafe { planner_entry(|| crate::plan::pb::read_plan::export_dim_cost(r, c, f)) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_read_cost(
    r: *mut c_void,
    c: *mut c_void,
    f: *mut sift_abi::HostRelOptInfo,
) -> f64 {
    unsafe { planner_entry(|| crate::plan::pb::read_plan::export_read_cost(r, c, f)) }
}

pub unsafe extern "C" fn sift_agg_scope_join_cost(c: *mut c_void, f: u32) -> f64 {
    unsafe { planner_entry(|| crate::plan::pb::read_plan::export_scope_join_cost(c, f)) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn cte_runs_agg_scan(s: *mut c_void) -> bool {
    unsafe { planner_entry(|| crate::plan::pb::cte::cte_runs_agg_scan_rs(s)) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn cte_prepare_cte_variant(
    ps: *mut c_void,
    ca: *mut c_void,
    nm: *mut c_void,
    hc: bool,
    md: bool,
    w: *mut c_void,
    cxo: *mut c_void,
) -> *mut c_void {
    unsafe {
        planner_entry(|| {
            crate::plan::pb::cte::cte_prepare_variant_rs(ps, ca.cast(), nm, hc, md, w, cxo.cast())
        })
    }
}

pub unsafe extern "C" fn sift_cte_resolve_values_rtes(
    q: *mut c_void,
    oq: *mut c_void,
) -> *mut c_void {
    unsafe { planner_entry(|| crate::plan::pb::cte::resolve_values_rtes_rs(q, oq)) }
}

pub unsafe extern "C" fn sift_gset_having_safe(q: *mut c_void) -> bool {
    unsafe { planner_entry(|| crate::plan::pb::gsets::gset_having_safe_rs(q)) }
}

pub unsafe extern "C" fn sift_gset_strip_bounded_arith(
    q: *mut c_void,
    n: *mut c_void,
) -> *mut c_void {
    unsafe { planner_entry(|| crate::plan::pb::gsets::strip_bounded_arith_mut(n, q)) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_index_advice(b: *mut c_void, s: *mut c_void) -> *mut c_void {
    unsafe { planner_entry(|| Ok(crate::plan::pb::gsets::index_advice_rs(b, s)?.cast())) }
}

pub unsafe extern "C" fn sift_agg_scope_index_advice(
    p: *mut c_void,
    d: *mut c_void,
    f: i16,
    m: i16,
) {
    unsafe { planner_entry(|| crate::plan::pb::gsets::scope_index_advice_rs(p, d, f, m)) }
}

pub unsafe extern "C" fn sift_agg_score_col(
    p: *mut c_void,
    e: *mut c_void,
    o: *mut c_void,
) -> bool {
    (unsafe { planner_entry(|| crate::plan::pb::gsets::export_score_col(p, e, o)) }) != 0
}

pub unsafe extern "C" fn sift_agg_reads_other_score(r: *mut c_void, ri: u32) -> bool {
    unsafe { planner_entry(|| crate::plan::pb::gsets::reads_other_score_rs(r.cast(), ri)) }
}

pub unsafe extern "C" fn sift_agg_source_group_path(
    r: *mut c_void,
    ir: *mut c_void,
    or_: *mut c_void,
    s: *mut c_void,
    ex: *mut c_void,
    ge: *mut c_void,
) {
    unsafe {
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
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_compile_aggregate(
    r: *mut c_void,
    l: *mut c_void,
    o: *mut c_void,
    ix: *mut c_void,
    ir: *mut c_void,
    tb: *mut c_void,
    ex_: *mut c_void,
    sp: *mut c_void,
    stl: *mut c_void,
    ge: *mut c_void,
) -> bool {
    unsafe {
        planner_entry(|| {
            crate::plan::pb::gsets::compile_aggregate_rs(
                r.cast(),
                l,
                o,
                ix,
                ir.cast(),
                tb,
                ex_,
                sp,
                stl,
                ge,
            )
        })
    }
}

pub unsafe extern "C" fn sift_agg_text_qual(p: *mut c_void, ri: *mut c_void) -> bool {
    unsafe { planner_entry(|| crate::plan::pb::gsets::text_qual_rs(p, ri)) }
}

pub unsafe extern "C" fn sift_agg_compile_text(p: *mut c_void) -> bool {
    unsafe { planner_entry(|| crate::plan::pb::gsets::compile_text_rs(p)) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_star_fit_push(
    x: *mut c_void,
    d: *mut c_void,
    k: c_int,
    o: *mut c_void,
) -> bool {
    unsafe {
        planner_entry(|| crate::plan::pb::join_star::star_fit_push_rs(x, d, k, ptr::null(), o))
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_star_scan_keys(
    r: *mut c_void,
    ix: *mut c_void,
    ks: *mut c_void,
    nk: c_int,
    im: u32,
    n: *mut c_void,
) -> *mut c_void {
    unsafe {
        planner_entry(|| crate::plan::pb::join_star::export_star_scan_keys(r, ix, ks, n, im, nk))
    }
}

pub unsafe extern "C" fn sift_agg_series_rte(
    r: *mut c_void,
    f: *mut sift_abi::HostRelOptInfo,
    l: *mut sift_abi::HostRelOptInfo,
    fn_: *mut c_void,
) -> bool {
    unsafe {
        planner_entry(|| crate::plan::pb::join_star::series_rte_rs(r.cast(), f, l, fn_.cast()))
    }
}

pub unsafe extern "C" fn sift_agg_series_seed(
    p: *mut c_void,
    l: *mut c_void,
    fn_: *mut c_void,
    lf: bool,
) -> bool {
    (unsafe { planner_entry(|| crate::plan::pb::join_star::export_series_seed(p, l, fn_, lf)) })
        != 0
}

pub unsafe extern "C" fn sift_agg_series_column(
    p: *mut c_void,
    v: *mut c_void,
    o: *mut c_void,
) -> bool {
    let mut request = crate::plan::pb::backend::jstar_fuse::SeriesColumn {
        plan: p,
        variable: v,
        output: o,
        ..Default::default()
    };
    unsafe { planner_entry(|| request.execute()) };
    request.found != 0
}

pub unsafe extern "C" fn sift_agg_series_quals(sh: *mut c_void) -> bool {
    let mut request = crate::plan::pb::backend::jstar_fuse::join_inputs::ElementColumn {
        shape: sh,
        ..Default::default()
    };
    unsafe { planner_entry(|| request.execute()) };
    request.found != 0
}

pub unsafe extern "C" fn sift_agg_semi_paths(
    r: *mut c_void,
    j: *mut c_void,
    o: *mut sift_abi::HostRelOptInfo,
    i: *mut sift_abi::HostRelOptInfo,
    jt: u32,
    ex: *mut c_void,
) {
    unsafe {
        planner_entry(|| {
            crate::plan::pb::join_star::semi_paths_rs(r.cast(), j.cast(), o, i, u64::from(jt), ex)
        })
    }
}

pub unsafe extern "C" fn sift_agg_join_rel_raises(
    r: *mut c_void,
    l: *mut sift_abi::HostRelOptInfo,
    rl: *mut sift_abi::PgBitmapset,
) -> bool {
    unsafe { planner_entry(|| crate::plan::pb::join_star::join_rel_raises_rs(r.cast(), l, rl)) }
}

pub unsafe extern "C" fn sift_agg_join_eclasses_raise(
    r: *mut c_void,
    rl: *mut sift_abi::PgBitmapset,
) -> bool {
    (unsafe {
        planner_entry(|| {
            crate::plan::pb::join_star::join_eclasses_raise_rs(r.cast(), rl).map(u64::from)
        })
    }) != 0
}

pub unsafe extern "C" fn sift_agg_join_dim_quals_raise(
    r: *mut c_void,
    rl: *mut sift_abi::PgBitmapset,
) -> bool {
    (unsafe {
        planner_entry(|| {
            crate::plan::pb::join_star::join_dim_quals_raise_rs(r.cast(), rl).map(u64::from)
        })
    }) != 0
}

pub unsafe extern "C" fn sift_agg_join_path_always_read_first(
    r: *mut c_void,
    p: *mut c_void,
    dr: *mut sift_abi::PgBitmapset,
    nb: bool,
) -> bool {
    unsafe {
        planner_entry(|| {
            crate::plan::pb::join_star::join_path_always_read_first_rs(r.cast(), p, dr, nb)
        })
    }
}

pub unsafe extern "C" fn sift_agg_join_dim_always_read(
    r: *mut c_void,
    o: *mut c_void,
    dr: *mut sift_abi::PgBitmapset,
) -> bool {
    (unsafe {
        planner_entry(|| {
            crate::plan::pb::join_star::join_dim_always_read_rs(r.cast(), o, dr).map(u64::from)
        })
    }) != 0
}
