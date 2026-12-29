use crate::plan::pb::exports::*;
pub unsafe fn sift_agg_join_fact_probe_quals(
    r: *mut sift_abi::PgNode,
    sh: *mut sift_abi::PgNode,
) -> Result<*mut sift_abi::PgNode, sift_host::SiftError> {
    let mut request = crate::plan::pb::backend::jstar_fuse::join_inputs::ProbeQuals {
        root: r.cast(),
        shape: sh.cast(),
    };
    (request.execute())?;
    Ok(request.root.cast())
}
pub unsafe fn sift_agg_join_dim_raises(
    r: *mut sift_abi::PgNode,
    d: *mut sift_abi::PgNode,
    pq: *mut sift_abi::PgNode,
) -> Result<bool, sift_host::SiftError> {
    let mut request = crate::plan::pb::backend::jstar_fuse::join_inputs::DimensionQuals {
        root: r.cast(),
        dimension: d.cast(),
        quals: pq.cast(),
        ..Default::default()
    };
    (request.execute())?;
    Ok(request.raises != 0)
}
pub unsafe fn sift_agg_join_memoize_params_may_raise(
    r: *mut sift_abi::PgNode,
    sh: *mut sift_abi::PgNode,
) -> Result<bool, sift_host::SiftError> {
    {
        crate::plan::pb::join_safety::join_memoize_params_may_raise_impl(
            r.cast(),
            sh.cast_const().cast(),
        )
    }
}
pub unsafe fn sift_agg_tests_split(
    p: *mut crate::plan::abi::rewrite::CAggPlan,
    e: *mut sift_abi::handles::Expr,
) -> Result<*mut sift_abi::handles::Expr, sift_host::SiftError> {
    Ok((crate::plan::pb::join_safety::tests_split_impl(p.cast(), e.cast()))?.cast())
}
pub unsafe fn sift_agg_tests_contains_quals(
    p: *mut crate::plan::abi::rewrite::CAggPlan,
    cl: *mut sift_abi::handles::Expr,
    rs: *mut sift_abi::PgNode,
) -> Result<*mut sift_abi::PgList, sift_host::SiftError> {
    Ok(crate::plan::pb::join_star::tests_contains_quals_rs(p.cast(), cl.cast(), rs.cast())?.cast())
}
pub unsafe fn sift_star_lazy_resolve_ios_var(
    ps: *mut sift_abi::handles::PlanState,
    v: *mut sift_abi::handles::Var,
) -> Result<*mut sift_abi::handles::Var, sift_host::SiftError> {
    Ok((crate::plan::pb::join_star::export_star_lazy_resolve_ios(ps.cast(), v.cast()))?.cast())
}
pub unsafe fn sift_star_lazy_rewrite_ios_expr(
    n: *mut sift_abi::PgNode,
    cx: *mut sift_abi::HostMemCtx,
) -> Result<*mut sift_abi::PgNode, sift_host::SiftError> {
    Ok((crate::plan::pb::join_star::star_lazy_rewrite_ios_mut(n.cast(), cx.cast()))?.cast())
}
pub unsafe fn sift_star_lazy_match_index_keys_at(
    ix: *mut sift_abi::HostRel,
    of: c_int,
    nk: c_int,
    ka: *mut sift_abi::PgNode,
    kt: *mut sift_abi::PgNode,
    kc: *mut sift_abi::PgNode,
    ic: *mut sift_abi::PgNode,
    ep: *mut sift_abi::PgNode,
) -> Result<bool, sift_host::SiftError> {
    Ok(({
        crate::plan::pb::join_star::export_star_lazy_match_keys(
            ix.cast(),
            ka.cast(),
            kt.cast(),
            kc.cast(),
            ic.cast(),
            ep.cast(),
            of,
            nk,
        )
    })? != 0)
}
pub unsafe fn sift_star_lazy_match_const_col(
    ix: *mut sift_abi::HostRel,
    c: c_int,
    ie: *mut sift_abi::PgNode,
    sr: u32,
    sq: *mut sift_abi::PgList,
    sk: *mut sift_abi::handles::ScanKeyData,
) -> Result<bool, sift_host::SiftError> {
    {
        crate::plan::pb::join_star::star_lazy_match_const_col_rs(
            ix.cast(),
            c,
            ie.cast(),
            sr,
            sq.cast(),
            sk.cast(),
        )
    }
}
pub unsafe fn sift_star_lazy_set_index(
    lz: *mut sift_abi::handles::SiftStarLazy,
    ix: *mut sift_abi::HostRel,
    ic: *mut sift_abi::PgNode,
    ep: *mut sift_abi::PgNode,
    nc: c_int,
    cs: *mut sift_abi::handles::ScanKeyData,
    dr: c_int,
) -> Result<(), sift_host::SiftError> {
    {
        crate::plan::pb::join_star::export_star_lazy_set_index(
            lz.cast(),
            ix.cast(),
            ic.cast(),
            ep.cast(),
            cs.cast(),
            nc,
            dr,
        )
    }
}
pub unsafe extern "C" fn sift_agg_fuse_describe(
    ar: *mut sift_abi::handles::SiftAggFuseArm,
    rl: *mut sift_abi::HostRel,
    tb: bool,
    s: *mut sift_abi::handles::SiftAggSpec,
) {
    planner_entry(|| crate::plan::pb::fuse::fuse_describe_rs(ar.cast(), rl, tb, s.cast()))
}
pub unsafe extern "C" fn sift_agg_fuse_gates_fit(
    c: *mut sift_abi::handles::SiftAggFuseCohort,
) -> bool {
    planner_entry(|| crate::plan::pb::fuse::fuse_gates_fit_rs(c.cast()))
}
pub unsafe extern "C" fn sift_agg_fuse_prep_pass(
    c: *mut sift_abi::handles::SiftAggFuseCohort,
    ar: *mut sift_abi::handles::SiftAggScanArm,
    ps: *mut sift_abi::handles::PlanState,
    cx: *mut sift_abi::HostMemCtx,
    sr: *mut sift_abi::handles::SiftAggScanSrc,
    ip: bool,
    nk: *mut i32,
) -> *mut sift_abi::handles::ScanKeyData {
    planner_entry(|| {
        crate::plan::pb::fuse::fuse_prep_pass_rs(
            c.cast(),
            ar.cast(),
            ps.cast(),
            cx.cast(),
            sr.cast(),
            ip,
            nk.cast(),
        )
    })
    .cast()
}
pub unsafe extern "C" fn sift_agg_resolve_tz(nm: *mut core::ffi::c_char) -> *mut sift_abi::PgNode {
    planner_entry(|| crate::plan::pb::qual_fuse::export_resolve_tz(nm.cast())).cast()
}
pub unsafe fn sift_agg_utc_zone(e: *mut sift_abi::PgNode) -> bool {
    planner_entry(|| crate::plan::pb::qual_fuse::utc_zone_rs(e.cast()))
}
pub unsafe extern "C" fn sift_agg_calendar_step(
    e: *mut sift_abi::PgNode,
    ri: u32,
    c: *mut sift_abi::PgNode,
    lc: *mut bool,
) -> i64 {
    let (step, col, local) =
        planner_entry(|| crate::plan::pb::qual_fuse::calendar_step_rs(e.cast(), ri));
    if step > 0 {
        unsafe {
            *c.cast::<*const sift_abi::PgNode>() = col;
            *lc.cast::<bool>() = local;
        }
    }
    step
}
pub unsafe fn sift_agg_step_open(
    cx: *mut sift_abi::HostMemCtx,
    e: *mut sift_abi::PgNode,
    ri: u32,
    o: *mut sift_abi::handles::SiftAggStep,
    c: *mut sift_abi::PgNode,
) -> Result<bool, sift_host::SiftError> {
    Ok(
        ({ crate::plan::pb::qual_fuse::export_step_open(cx, e.cast(), o.cast(), c.cast(), ri) })?
            != 0,
    )
}
pub unsafe extern "C" fn sift_agg_step_runs(
    st: *mut sift_abi::handles::SiftAggStep,
    v: *mut sift_abi::handles::SiftVec,
    bs: *mut sift_abi::handles::SiftBatchSel,
    hd: *mut sift_abi::handles::SiftBatchSel,
    ho: *mut u16,
) {
    planner_entry(|| {
        crate::plan::pb::qual_fuse::step_runs_rs(
            st.cast(),
            v.cast(),
            bs.cast(),
            hd.cast(),
            ho.cast(),
        )
    })
}
pub unsafe extern "C" fn sift_agg_step_text(us: i64) -> *mut core::ffi::c_char {
    planner_entry(|| {
        Ok(crate::plan::pb::qual_fuse::step_text_rs(us)?
            .cast_mut()
            .cast())
    })
}
pub unsafe extern "C" fn sift_agg_json_exception_read(
    ty: u32,
    jc: bool,
    pl: *mut core::ffi::c_char,
    ln: u32,
    cx: *mut sift_abi::HostMemCtx,
    o: *mut sift_abi::handles::SiftAggJsonValue,
) -> u32 {
    (planner_entry(|| {
        Ok(crate::plan::pb::fuse::json_exc_read_rs(ty, jc, pl.cast(), ln, cx, o.cast())? as u64)
    })) as u32
}
pub unsafe extern "C" fn sift_agg_json_exception_raise(
    ty: u32,
    jc: bool,
    pl: *mut core::ffi::c_char,
    ln: u32,
    cx: *mut sift_abi::HostMemCtx,
) {
    planner_entry(|| crate::plan::pb::qual_fuse::export_json_exc_raise(pl.cast(), cx, ty, jc, ln))
}
pub unsafe extern "C" fn sift_agg_json_float_int(ty: u32, f: f64, o: *mut u64) -> u32 {
    (planner_entry(|| {
        crate::plan::pb::qual_fuse::json_float_int_rs(ty, f, o.cast()).map(u64::from)
    })) as u32
}
pub unsafe extern "C" fn sift_agg_json_float_int_raise(ty: u32, f: f64) {
    planner_entry(|| crate::plan::pb::qual_fuse::export_json_float_int_raise(ty, f))
}
pub unsafe extern "C" fn sift_agg_range_join_prune(
    r: *mut sift_abi::HostPlannerInfo,
    l: *mut sift_abi::HostRelOptInfo,
    ix: *mut sift_abi::HostIndexOptInfo,
    s: *mut sift_abi::handles::SiftAggSpec,
    v: *mut sift_abi::handles::SiftCardStatsView,
    gr: f64,
) -> f64 {
    planner_entry(|| {
        crate::plan::pb::range::range_join_prune_rs(r.cast(), l, ix, s.cast(), v.cast(), gr)
    })
}
pub unsafe fn sift_agg_range_join_list_vals(
    r: *mut sift_abi::PgNode,
    t: *mut sift_abi::PgNode,
    rs: c_int,
    an: bool,
    o: *mut sift_abi::PgNode,
) -> Result<bool, sift_host::SiftError> {
    let values = (crate::plan::pb::range::range_join_list_vals(r.cast(), t.cast(), rs, an))?;
    unsafe { *o.cast::<*mut sift_abi::PgNode>() = values.unwrap_or(ptr::null_mut()) };
    Ok(values.is_some())
}
pub unsafe extern "C" fn sift_agg_range_join_periods(
    r: *mut sift_abi::HostPlannerInfo,
    l: *mut sift_abi::HostRelOptInfo,
    s: *mut sift_abi::PgNode,
    ao: *mut i16,
    cb: *mut sift_abi::PgNode,
    cx: *mut sift_abi::HostMemCtx,
    wd: *mut f64,
    cs: *mut f64,
) -> bool {
    planner_entry(|| {
        crate::plan::pb::range_win::range_join_periods_rs(
            r.cast(),
            l.cast(),
            s.cast(),
            ao.cast(),
            cb.cast(),
            cx.cast(),
            wd.cast(),
            cs.cast(),
        )
    })
}
pub unsafe fn sift_agg_win_frame(
    wc: *mut sift_abi::handles::WindowClause,
    rg: *mut sift_abi::PgNode,
    hf: *mut sift_abi::PgNode,
    fr: *mut sift_abi::PgNode,
) -> bool {
    (planner_entry(|| {
        Ok(u64::from(crate::plan::pb::range_win::win_frame_rs(
            wc.cast(),
            rg.cast(),
            hf.cast(),
            fr,
        )))
    })) != 0
}
pub unsafe fn sift_agg_win_rolling_frame(
    wc: *mut sift_abi::handles::WindowClause,
    o: *mut sift_abi::PgNode,
) -> bool {
    planner_entry(|| crate::plan::pb::range_win::win_rolling_frame_rs(wc.cast(), o))
}
pub unsafe fn sift_agg_win_compatible_order(
    wcs: *mut sift_abi::PgList,
    te: *mut sift_abi::PgList,
    bo: *mut sift_abi::PgNode,
) -> bool {
    (planner_entry(|| {
        crate::plan::pb::range_win::win_compat_order_rs(wcs, te.cast(), bo.cast()).map(u64::from)
    })) != 0
}
pub unsafe fn sift_agg_window_alloc(sp: *mut sift_abi::PgNode, np: c_int, no: c_int, nf: c_int) {
    let mut request = crate::plan::pb::backend::win_scope::range_win::AllocateWindow {
        spec: sp,
        partitions: i64::from(np),
        ordering: i64::from(no),
        functions: i64::from(nf),
    };
    planner_entry(|| request.execute());
}
pub unsafe fn sift_agg_window_datum(
    s: *mut sift_abi::PgNode,
    f: c_int,
    v: *mut sift_abi::PgNode,
) -> u64 {
    planner_entry(|| crate::plan::pb::range_win::win_datum_rs(s.cast(), f, v.cast()))
}
pub unsafe fn sift_agg_window_open(
    cx: *mut sift_abi::HostMemCtx,
    sp: *mut sift_abi::PgNode,
    sr: *mut sift_abi::handles::SiftAggSource,
    cy: *mut sift_abi::PgNode,
    em: *mut sift_abi::PgNode,
    ea: *mut sift_abi::PgNode,
) -> *mut sift_abi::PgNode {
    let mut request = crate::plan::pb::backend::win_scope::range_win::RunWindow {
        context: cx.cast(),
        spec: sp,
        source: sr.cast(),
        cycle: cy,
        emit: em,
        argument: ea,
    };
    planner_entry(|| request.execute());
    request.context.cast()
}
pub unsafe fn sift_agg_window_step(r: *mut sift_abi::PgNode) -> bool {
    let mut request = crate::plan::pb::backend::win_scope::range_win::WindowStep {
        state: r,
        ..Default::default()
    };
    planner_entry(|| request.execute());
    request.ready != 0
}
pub unsafe extern "C" fn sift_agg_scope_spec_pack(
    s: *mut sift_abi::handles::ScopeSpec,
) -> *mut sift_abi::PgList {
    planner_entry(|| crate::plan::pb::range_win::scope_spec_pack_rs(s.cast())).cast()
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_scope_spec_unpack(
    pk: *mut sift_abi::PgList,
) -> *mut sift_abi::handles::ScopeSpec {
    planner_entry(|| crate::plan::pb::range_win::scope_spec_unpack_rs(pk.cast_const().cast()))
        .cast()
}
pub unsafe fn sift_scope_read_indexes(
    hp: *mut sift_abi::HostRel,
) -> Result<*mut sift_abi::PgList, sift_host::SiftError> {
    Ok((crate::plan::pb::range_win::scope_read_indexes_rs(hp.cast()))?.cast())
}
pub unsafe extern "C" fn sift_datebin_raise(s: u32) {
    planner_entry(|| crate::plan::pb::range_win::export_datebin_raise(s))
}
pub unsafe fn sift_numavg_datum(a: *mut sift_abi::PgNode) -> u64 {
    planner_entry(|| crate::plan::pb::range_win::export_numavg_datum(a))
}
pub unsafe fn sift_agg_scope_compile_member_rollup(
    p: *mut sift_abi::handles::ScopePlan,
    tl: *mut sift_abi::PgList,
) -> Result<bool, sift_host::SiftError> {
    crate::plan::pb::scope::scope_compile_member_rollup_rs(p.cast(), tl.cast())
}
pub unsafe fn sift_agg_scope_union_key_col(
    u: *mut sift_abi::PgNode,
    lg: *mut sift_abi::PgNode,
) -> Result<i16, sift_host::SiftError> {
    Ok(crate::plan::pb::scope::export_scope_union_key_col(u.cast(), lg.cast())? as i16)
}
pub unsafe fn sift_agg_scope_open(
    p: *mut sift_abi::handles::ScopePlan,
) -> Result<(), sift_host::SiftError> {
    crate::plan::pb::scope::scope_open_rs(p.cast())
}
pub unsafe fn sift_agg_scope_index_usable(
    p: *mut sift_abi::handles::ScopePlan,
    ix: *mut sift_abi::HostIndexOptInfo,
) -> Result<bool, sift_host::SiftError> {
    crate::plan::pb::scope::scope_index_usable_rs(p.cast(), ix)
}
pub unsafe fn sift_agg_scope_close(
    p: *mut sift_abi::handles::ScopePlan,
) -> Result<(), sift_host::SiftError> {
    let mut request =
        crate::plan::pb::backend::win_scope::scope_summary::CloseScope { plan: p.cast() };
    (request.execute())?;
    Ok(())
}
pub unsafe fn sift_agg_scope_count(
    p: *mut sift_abi::handles::ScopePlan,
) -> Result<c_int, sift_host::SiftError> {
    let mut request = crate::plan::pb::backend::win_scope::scope_summary::FinishSummary {
        plan: p.cast(),
        ..Default::default()
    };
    (request.execute())?;
    Ok(request.count as c_int)
}
pub unsafe fn sift_agg_scope_candidate(
    p: *mut sift_abi::handles::ScopePlan,
    l: *mut sift_abi::HostIndexOptInfo,
    ix: *mut sift_abi::HostIndexOptInfo,
) -> Result<bool, sift_host::SiftError> {
    crate::plan::pb::scope::scope_candidate_rs(p.cast(), l.cast(), ix)
}
pub unsafe fn sift_agg_scope_out_float_sum_has_nan(
    r: *mut sift_abi::PgNode,
    o: *mut sift_abi::HostRelOptInfo,
) -> Result<bool, sift_host::SiftError> {
    crate::plan::pb::scope::scope_out_float_sum_has_nan_rs(r.cast(), o)
}
pub unsafe fn sift_agg_marker_take(
    p: *mut crate::plan::abi::rewrite::CAggPlan,
    ri: *mut sift_abi::handles::RestrictInfo,
) -> Result<bool, sift_host::SiftError> {
    crate::plan::pb::rollup_markers::marker_take_rs(p.cast(), ri.cast())
}
pub unsafe extern "C" fn sift_agg_marker_joins(p: *mut crate::plan::abi::rewrite::CAggPlan) {
    planner_entry(|| crate::plan::pb::scope::marker_joins_rs(p.cast()))
}
pub unsafe extern "C" fn sift_agg_marker_pack(
    m: *mut sift_abi::handles::SiftAggMarker,
) -> *mut sift_abi::PgList {
    planner_entry(|| crate::plan::pb::rollup_markers::marker_pack_rs(m.cast())).cast()
}
pub unsafe extern "C" fn sift_agg_marker_unpack(
    l: *mut sift_abi::PgList,
) -> *mut sift_abi::handles::SiftAggMarker {
    planner_entry(|| crate::plan::pb::rollup_markers::marker_unpack_rs(l)).cast()
}
pub unsafe extern "C" fn sift_agg_marker_begin(
    s: *mut sift_abi::handles::SiftAggSpec,
    e: *mut sift_abi::PgExecutorState,
    ef: c_int,
) {
    let mut request = crate::plan::pb::backend::win_scope::scope_summary::BindMarker {
        state: s.cast(),
        estate: e.cast(),
        flags: i64::from(ef),
    };
    planner_entry(|| request.execute());
}
pub unsafe fn sift_agg_marker_explain(
    m: *mut sift_abi::handles::SiftAggMarker,
    ix: u32,
    es: *mut sift_abi::PgExplainState,
) {
    let mut request = crate::plan::pb::backend::win_scope::scope_summary::ExplainScopeMarker {
        marker: m.cast(),
        explain: es,
        index: u64::from(ix),
    };
    planner_entry(|| request.execute());
}
pub unsafe fn sift_agg_stat_int_span(
    root: *mut sift_abi::HostPlannerInfo,
    v: *const sift_abi::handles::Var,
    ru: bool,
    lo: *mut i64,
    hi: *mut i64,
    ndv: *mut f64,
    isdef: *mut bool,
) -> Result<bool, sift_host::SiftError> {
    let (found, lower, upper, distinct, default) =
        (crate::plan::pb::cost_share::stat_int_span(root, v.cast(), ru))?;
    unsafe {
        *lo = lower;
        *hi = upper;
        sift_pg_base::guard::write_opt(ndv, distinct);
        sift_pg_base::guard::write_opt(isdef, default);
    }
    Ok(found)
}
