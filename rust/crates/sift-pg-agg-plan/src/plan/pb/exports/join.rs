use crate::plan::pb::exports::*;
pub unsafe extern "C" fn sift_agg_join_fact_probe_quals(
    r: *mut c_void,
    sh: *mut c_void,
) -> *mut c_void {
    let mut request =
        crate::plan::pb::backend::jstar_fuse::join_inputs::ProbeQuals { root: r, shape: sh };
    planner_entry(|| request.execute());
    request.root
}
pub unsafe extern "C" fn sift_agg_join_dim_raises(
    r: *mut c_void,
    d: *mut c_void,
    pq: *mut c_void,
) -> bool {
    let mut request = crate::plan::pb::backend::jstar_fuse::join_inputs::DimensionQuals {
        root: r,
        dimension: d,
        quals: pq,
        ..Default::default()
    };
    planner_entry(|| request.execute());
    request.raises != 0
}
pub unsafe extern "C" fn sift_agg_join_memoize_params_may_raise(
    r: *mut c_void,
    sh: *mut c_void,
) -> bool {
    planner_entry(|| crate::plan::pb::join_safety::join_memoize_params_may_raise_impl(r.cast(), sh))
}
pub unsafe extern "C" fn sift_agg_tests_split(p: *mut c_void, e: *mut c_void) -> *mut c_void {
    planner_entry(|| crate::plan::pb::join_safety::tests_split_impl(p, e))
}
pub unsafe extern "C" fn sift_agg_tests_contains_quals(
    p: *mut c_void,
    cl: *mut c_void,
    rs: *mut c_void,
) -> *mut c_void {
    planner_entry(|| crate::plan::pb::join_star::tests_contains_quals_rs(p, cl, rs.cast()))
}
pub unsafe extern "C" fn sift_star_lazy_resolve_ios_var(
    ps: *mut c_void,
    v: *mut c_void,
) -> *mut c_void {
    planner_entry(|| crate::plan::pb::join_star::export_star_lazy_resolve_ios(ps, v))
}
pub unsafe extern "C" fn sift_star_lazy_rewrite_ios_expr(
    n: *mut c_void,
    cx: *mut c_void,
) -> *mut c_void {
    planner_entry(|| crate::plan::pb::join_star::star_lazy_rewrite_ios_mut(n, cx))
}
pub unsafe extern "C" fn sift_star_lazy_match_index_keys_at(
    ix: *mut c_void,
    of: c_int,
    nk: c_int,
    ka: *mut c_void,
    kt: *mut c_void,
    kc: *mut c_void,
    ic: *mut c_void,
    ep: *mut c_void,
) -> bool {
    (planner_entry(|| {
        crate::plan::pb::join_star::export_star_lazy_match_keys(ix, ka, kt, kc, ic, ep, of, nk)
    })) != 0
}
pub unsafe extern "C" fn sift_star_lazy_match_const_col(
    ix: *mut c_void,
    c: c_int,
    ie: *mut c_void,
    sr: u32,
    sq: *mut c_void,
    sk: *mut c_void,
) -> bool {
    planner_entry(|| {
        crate::plan::pb::join_star::star_lazy_match_const_col_rs(ix, c, ie, sr, sq, sk)
    })
}
pub unsafe extern "C" fn sift_star_lazy_set_index(
    lz: *mut c_void,
    ix: *mut c_void,
    ic: *mut c_void,
    ep: *mut c_void,
    nc: c_int,
    cs: *mut c_void,
    dr: c_int,
) {
    planner_entry(|| {
        crate::plan::pb::join_star::export_star_lazy_set_index(lz, ix, ic, ep, cs, nc, dr)
    })
}
pub unsafe extern "C" fn sift_agg_fuse_describe(
    ar: *mut c_void,
    rl: *mut c_void,
    tb: bool,
    s: *mut c_void,
) {
    planner_entry(|| crate::plan::pb::fuse::fuse_describe_rs(ar, rl, tb, s))
}
pub unsafe extern "C" fn sift_agg_fuse_gates_fit(c: *mut c_void) -> bool {
    planner_entry(|| crate::plan::pb::fuse::fuse_gates_fit_rs(c))
}
pub unsafe extern "C" fn sift_agg_fuse_prep_pass(
    c: *mut c_void,
    ar: *mut c_void,
    ps: *mut c_void,
    cx: *mut c_void,
    sr: *mut c_void,
    ip: bool,
    nk: *mut c_void,
) -> *mut c_void {
    planner_entry(|| crate::plan::pb::fuse::fuse_prep_pass_rs(c, ar, ps, cx, sr, ip, nk.cast()))
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_resolve_tz(nm: *mut c_void) -> *mut c_void {
    planner_entry(|| crate::plan::pb::qual_fuse::export_resolve_tz(nm))
}
pub unsafe fn sift_agg_utc_zone(e: *mut c_void) -> bool {
    planner_entry(|| crate::plan::pb::qual_fuse::utc_zone_rs(e))
}
pub unsafe extern "C" fn sift_agg_calendar_step(
    e: *mut c_void,
    ri: u32,
    c: *mut c_void,
    lc: *mut c_void,
) -> i64 {
    let (step, col, local) = planner_entry(|| crate::plan::pb::qual_fuse::calendar_step_rs(e, ri));
    if step > 0 {
        unsafe {
            *c.cast::<*const c_void>() = col;
            *lc.cast::<bool>() = local;
        }
    }
    step
}
pub unsafe extern "C" fn sift_agg_step_open(
    cx: *mut c_void,
    e: *mut c_void,
    ri: u32,
    o: *mut c_void,
    c: *mut c_void,
) -> bool {
    (planner_entry(|| crate::plan::pb::qual_fuse::export_step_open(cx, e, o, c, ri))) != 0
}
pub unsafe extern "C" fn sift_agg_step_runs(
    st: *mut c_void,
    v: *mut c_void,
    bs: *mut c_void,
    hd: *mut c_void,
    ho: *mut c_void,
) {
    planner_entry(|| crate::plan::pb::qual_fuse::step_runs_rs(st, v, bs, hd, ho.cast()))
}
pub unsafe extern "C" fn sift_agg_step_text(us: i64) -> *mut c_void {
    planner_entry(|| {
        Ok(crate::plan::pb::qual_fuse::step_text_rs(us)?
            .cast_mut()
            .cast())
    })
}
pub unsafe extern "C" fn sift_agg_json_exception_read(
    ty: u32,
    jc: bool,
    pl: *mut c_void,
    ln: u32,
    cx: *mut sift_abi::HostMemCtx,
    o: *mut c_void,
) -> u32 {
    (planner_entry(|| {
        Ok(crate::plan::pb::fuse::json_exc_read_rs(ty, jc, pl.cast(), ln, cx, o)? as u64)
    })) as u32
}
pub unsafe extern "C" fn sift_agg_json_exception_raise(
    ty: u32,
    jc: bool,
    pl: *mut c_void,
    ln: u32,
    cx: *mut c_void,
) {
    planner_entry(|| crate::plan::pb::qual_fuse::export_json_exc_raise(pl, cx, ty, jc, ln))
}
pub unsafe extern "C" fn sift_agg_json_float_int(ty: u32, f: f64, o: *mut c_void) -> u32 {
    (planner_entry(|| {
        crate::plan::pb::qual_fuse::json_float_int_rs(ty, f, o.cast()).map(u64::from)
    })) as u32
}
pub unsafe extern "C" fn sift_agg_json_float_int_raise(ty: u32, f: f64) {
    planner_entry(|| crate::plan::pb::qual_fuse::export_json_float_int_raise(ty, f))
}
pub unsafe extern "C" fn sift_agg_range_join_prune(
    r: *mut c_void,
    l: *mut sift_abi::HostRelOptInfo,
    ix: *mut sift_abi::HostIndexOptInfo,
    s: *mut c_void,
    v: *mut c_void,
    gr: f64,
) -> f64 {
    planner_entry(|| crate::plan::pb::range::range_join_prune_rs(r.cast(), l, ix, s, v.cast(), gr))
}
pub unsafe extern "C" fn sift_agg_range_join_list_vals(
    r: *mut c_void,
    t: *mut c_void,
    rs: c_int,
    an: bool,
    o: *mut c_void,
) -> bool {
    let values =
        planner_entry(|| crate::plan::pb::range::range_join_list_vals(r.cast(), t, rs, an));
    unsafe { *o.cast::<*mut c_void>() = values.unwrap_or(ptr::null_mut()) };
    values.is_some()
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_range_join_periods(
    r: *mut c_void,
    l: *mut sift_abi::HostRelOptInfo,
    s: *mut c_void,
    ao: *mut c_void,
    cb: *mut c_void,
    cx: *mut c_void,
    wd: *mut c_void,
    cs: *mut c_void,
) -> bool {
    planner_entry(|| {
        crate::plan::pb::range_win::range_join_periods_rs(r.cast(), l, s, ao, cb, cx, wd, cs)
    })
}
pub unsafe extern "C" fn sift_agg_win_frame(
    wc: *mut c_void,
    rg: *mut c_void,
    hf: *mut c_void,
    fr: *mut c_void,
) -> bool {
    (planner_entry(|| {
        Ok(u64::from(crate::plan::pb::range_win::win_frame_rs(
            wc,
            rg.cast(),
            hf.cast(),
            fr,
        )))
    })) != 0
}
pub unsafe extern "C" fn sift_agg_win_rolling_frame(wc: *mut c_void, o: *mut c_void) -> bool {
    planner_entry(|| crate::plan::pb::range_win::win_rolling_frame_rs(wc, o))
}
pub unsafe extern "C" fn sift_agg_win_compatible_order(
    wcs: *mut sift_abi::PgList,
    te: *mut c_void,
    bo: *mut c_void,
) -> bool {
    (planner_entry(|| {
        crate::plan::pb::range_win::win_compat_order_rs(wcs, te.cast(), bo.cast()).map(u64::from)
    })) != 0
}
pub unsafe extern "C" fn sift_agg_window_alloc(sp: *mut c_void, np: c_int, no: c_int, nf: c_int) {
    let mut request = crate::plan::pb::backend::win_scope::range_win::AllocateWindow {
        spec: sp,
        partitions: i64::from(np),
        ordering: i64::from(no),
        functions: i64::from(nf),
    };
    planner_entry(|| request.execute());
}
pub unsafe extern "C" fn sift_agg_window_datum(s: *mut c_void, f: c_int, v: *mut c_void) -> u64 {
    planner_entry(|| crate::plan::pb::range_win::win_datum_rs(s, f, v))
}
pub unsafe extern "C" fn sift_agg_window_open(
    cx: *mut c_void,
    sp: *mut c_void,
    sr: *mut c_void,
    cy: *mut c_void,
    em: *mut c_void,
    ea: *mut c_void,
) -> *mut c_void {
    let mut request = crate::plan::pb::backend::win_scope::range_win::RunWindow {
        context: cx,
        spec: sp,
        source: sr,
        cycle: cy,
        emit: em,
        argument: ea,
    };
    planner_entry(|| request.execute());
    request.context
}
pub unsafe extern "C" fn sift_agg_window_step(r: *mut c_void) -> bool {
    let mut request = crate::plan::pb::backend::win_scope::range_win::WindowStep {
        state: r,
        ..Default::default()
    };
    planner_entry(|| request.execute());
    request.ready != 0
}
pub unsafe extern "C" fn sift_agg_scope_spec_pack(s: *mut c_void) -> *mut c_void {
    planner_entry(|| crate::plan::pb::range_win::scope_spec_pack_rs(s))
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_scope_spec_unpack(pk: *mut c_void) -> *mut c_void {
    planner_entry(|| crate::plan::pb::range_win::scope_spec_unpack_rs(pk))
}
pub unsafe extern "C" fn sift_scope_read_indexes(hp: *mut c_void) -> *mut c_void {
    planner_entry(|| crate::plan::pb::range_win::scope_read_indexes_rs(hp.cast()))
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_datebin_raise(s: u32) {
    planner_entry(|| crate::plan::pb::range_win::export_datebin_raise(s))
}
pub unsafe extern "C" fn sift_numavg_datum(a: *mut c_void) -> u64 {
    planner_entry(|| crate::plan::pb::range_win::export_numavg_datum(a))
}
pub unsafe extern "C" fn sift_agg_scope_compile_member_rollup(
    p: *mut c_void,
    tl: *mut c_void,
) -> bool {
    planner_entry(|| crate::plan::pb::scope::scope_compile_member_rollup_rs(p, tl.cast()))
}
pub unsafe extern "C" fn sift_agg_scope_union_key_col(u: *mut c_void, lg: *mut c_void) -> i16 {
    (planner_entry(|| crate::plan::pb::scope::export_scope_union_key_col(u, lg))) as i16
}
pub unsafe extern "C" fn sift_agg_scope_open(p: *mut c_void) {
    planner_entry(|| crate::plan::pb::scope::scope_open_rs(p))
}
pub unsafe extern "C" fn sift_agg_scope_index_usable(
    p: *mut c_void,
    ix: *mut sift_abi::HostIndexOptInfo,
) -> bool {
    planner_entry(|| crate::plan::pb::scope::scope_index_usable_rs(p, ix))
}
pub unsafe extern "C" fn sift_agg_scope_close(p: *mut c_void) {
    let mut request = crate::plan::pb::backend::win_scope::scope_summary::CloseScope { plan: p };
    planner_entry(|| request.execute());
}
pub unsafe extern "C" fn sift_agg_scope_count(p: *mut c_void) -> c_int {
    let mut request = crate::plan::pb::backend::win_scope::scope_summary::FinishSummary {
        plan: p,
        ..Default::default()
    };
    planner_entry(|| request.execute());
    request.count as c_int
}
pub unsafe extern "C" fn sift_agg_scope_candidate(
    p: *mut c_void,
    l: *mut sift_abi::HostIndexOptInfo,
    ix: *mut sift_abi::HostIndexOptInfo,
) -> bool {
    planner_entry(|| crate::plan::pb::scope::scope_candidate_rs(p, l.cast(), ix))
}
pub unsafe extern "C" fn sift_agg_scope_out_float_sum_has_nan(
    r: *mut c_void,
    o: *mut sift_abi::HostRelOptInfo,
) -> bool {
    planner_entry(|| crate::plan::pb::scope::scope_out_float_sum_has_nan_rs(r.cast(), o))
}
pub unsafe extern "C" fn sift_agg_marker_take(p: *mut c_void, ri: *mut c_void) -> bool {
    planner_entry(|| crate::plan::pb::rollup_markers::marker_take_rs(p, ri))
}
pub unsafe extern "C" fn sift_agg_marker_joins(p: *mut c_void) {
    planner_entry(|| crate::plan::pb::scope::marker_joins_rs(p))
}
pub unsafe extern "C" fn sift_agg_marker_pack(m: *mut c_void) -> *mut c_void {
    planner_entry(|| crate::plan::pb::rollup_markers::marker_pack_rs(m))
}
pub unsafe extern "C" fn sift_agg_marker_unpack(l: *mut sift_abi::PgList) -> *mut c_void {
    planner_entry(|| crate::plan::pb::rollup_markers::marker_unpack_rs(l))
}
pub unsafe extern "C" fn sift_agg_marker_begin(s: *mut c_void, e: *mut c_void, ef: c_int) {
    let mut request = crate::plan::pb::backend::win_scope::scope_summary::BindMarker {
        state: s,
        estate: e.cast(),
        flags: i64::from(ef),
    };
    planner_entry(|| request.execute());
}
pub unsafe fn sift_agg_marker_explain(m: *mut c_void, ix: u32, es: *mut sift_abi::PgExplainState) {
    let mut request = crate::plan::pb::backend::win_scope::scope_summary::ExplainScopeMarker {
        marker: m,
        explain: es,
        index: u64::from(ix),
    };
    planner_entry(|| request.execute());
}
pub unsafe extern "C" fn sift_agg_stat_int_span(
    root: *mut sift_abi::HostPlannerInfo,
    v: *const c_void,
    ru: bool,
    lo: *mut i64,
    hi: *mut i64,
    ndv: *mut f64,
    isdef: *mut bool,
) -> bool {
    let (found, lower, upper, distinct, default) =
        planner_entry(|| crate::plan::pb::cost_share::stat_int_span(root, v, ru));
    unsafe {
        *lo = lower;
        *hi = upper;
        sift_pg_base::guard::write_opt(ndv, distinct);
        sift_pg_base::guard::write_opt(isdef, default);
    }
    found
}
#[unsafe(no_mangle)]
pub static sift_vtbl_agg_plan_plan_pb_exports_part3: sift_pg_base::FnTable<16> =
    sift_pg_base::FnTable([
        sift_agg_calendar_step as *const ::core::ffi::c_void,
        sift_agg_fuse_describe as *const ::core::ffi::c_void,
        sift_agg_fuse_gates_fit as *const ::core::ffi::c_void,
        sift_agg_fuse_prep_pass as *const ::core::ffi::c_void,
        sift_agg_json_exception_raise as *const ::core::ffi::c_void,
        sift_agg_json_exception_read as *const ::core::ffi::c_void,
        sift_agg_json_float_int as *const ::core::ffi::c_void,
        sift_agg_json_float_int_raise as *const ::core::ffi::c_void,
        sift_agg_marker_begin as *const ::core::ffi::c_void,
        sift_agg_marker_pack as *const ::core::ffi::c_void,
        sift_agg_marker_unpack as *const ::core::ffi::c_void,
        sift_agg_range_join_prune as *const ::core::ffi::c_void,
        sift_agg_resolve_tz as *const ::core::ffi::c_void,
        sift_agg_step_runs as *const ::core::ffi::c_void,
        sift_agg_step_text as *const ::core::ffi::c_void,
        sift_datebin_raise as *const ::core::ffi::c_void,
    ]);
