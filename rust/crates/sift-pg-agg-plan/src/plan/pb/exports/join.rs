use crate::plan::pb::exports::*;
pub unsafe fn sift_agg_join_fact_probe_quals(
    r: *mut sift_abi::PgNode,
    sh: *mut sift_abi::PgNode,
) -> Result<*mut sift_abi::PgNode, sift_host::SiftError> {
    unsafe {
        let out = crate::plan::pb::backend::jstar_fuse::join_inputs::probe_quals(
            sift_pg_base::pg::borrow::PgRef::from_raw(r.cast()),
            sift_pg_base::pg::borrow::PgRef::from_raw(sh),
        )?;
        Ok(out.map_or(core::ptr::null_mut(), sift_pg_base::pg::borrow::PgRef::as_ptr))
    }
}
pub unsafe fn sift_agg_join_dim_raises(
    r: *mut sift_abi::PgNode,
    d: *mut sift_abi::PgNode,
    pq: *mut sift_abi::PgNode,
) -> Result<bool, sift_host::SiftError> {
    unsafe {
        crate::plan::pb::backend::jstar_fuse::join_inputs::dimension_quals(
            sift_pg_base::pg::borrow::PgRef::from_raw(r.cast()),
            sift_pg_base::pg::borrow::PgRef::from_raw(d),
            sift_pg_base::pg::borrow::PgRef::from_raw(pq),
        )
    }
}
pub unsafe extern "C" fn sift_agg_fuse_describe(
    ar: *mut sift_abi::handles::SiftAggFuseArm,
    rl: *mut sift_abi::HostRel,
    tb: bool,
    s: *mut sift_abi::handles::SiftAggSpec,
) {
    planner_entry(|| unsafe {
        crate::plan::pb::fuse::fuse_describe_rs(
            sift_pg_base::pg::borrow::PgRef::from_raw(ar.cast()),
            sift_pg_base::pg::borrow::PgRef::from_raw(rl.cast()),
            tb,
            sift_pg_base::pg::borrow::PgRef::from_raw(s.cast()),
        )
    })
}
pub unsafe fn sift_agg_fuse_gates_fit(c: *mut sift_abi::handles::SiftAggFuseCohort) -> bool {
    planner_entry(|| {
        crate::plan::pb::fuse::fuse_gates_fit_rs(unsafe { sift_pg_base::pg::borrow::PgRef::from_raw(c.cast()) })
    })
}
pub unsafe extern "C" fn sift_agg_fuse_prep_pass(
    c: *mut sift_abi::handles::SiftAggFuseCohort,
    ar: *mut sift_abi::handles::SiftAggScanArm,
    ps: *mut sift_pg_sys::pg::PlanState,
    cx: *mut sift_abi::HostMemCtx,
    sr: *mut sift_abi::handles::SiftAggScanSrc,
    ip: bool,
    nk: *mut i32,
) -> *mut sift_pg_sys::pg::ScanKeyData {
    planner_entry(|| unsafe {
        let out = crate::plan::pb::fuse::fuse_prep_pass_rs(
            sift_pg_base::pg::borrow::PgRef::from_raw(c.cast()),
            sift_pg_base::pg::borrow::PgRef::from_raw(ar.cast()),
            sift_pg_base::pg::borrow::PgRef::from_raw(ps),
            sift_pg_base::pg::borrow::PgRef::from_raw(cx),
            sift_pg_base::pg::borrow::PgRef::from_raw(sr.cast()),
            ip,
            &mut *nk,
        )?;
        Ok(out.map_or(core::ptr::null_mut(), sift_pg_base::pg::borrow::PgRef::as_ptr))
    })
}
pub unsafe extern "C" fn sift_agg_resolve_tz(nm: *mut core::ffi::c_char) -> *mut sift_abi::PgNode {
    planner_entry(|| crate::plan::host::pg::timezone(nm.cast())).cast()
}
pub unsafe extern "C" fn sift_agg_calendar_step(
    e: *mut sift_abi::PgNode,
    ri: u32,
    c: *mut sift_abi::PgNode,
    lc: *mut bool,
) -> i64 {
    let (step, col, local) = planner_entry(|| {
        crate::plan::pb::qual_fuse::calendar_step_rs(unsafe { sift_pg_base::pg::borrow::PgRef::from_raw(e.cast()) }, ri)
    });
    if step > 0 {
        unsafe {
            *c.cast::<*const sift_abi::PgNode>() = col.map_or(core::ptr::null(), |v| v.as_ptr().cast_const().cast());
            *lc.cast::<bool>() = local;
        }
    }
    step
}
pub unsafe extern "C" fn sift_agg_step_runs(
    st: *mut sift_abi::handles::SiftAggStep,
    v: *mut sift_abi::handles::SiftVec,
    bs: *mut sift_abi::handles::SiftBatchSel,
    hd: *mut sift_abi::handles::SiftBatchSel,
    ho: *mut u16,
) {
    planner_entry(|| unsafe {
        crate::plan::pb::qual_fuse::step_runs_rs(
            sift_pg_base::pg::borrow::PgRef::from_raw(st.cast()),
            sift_pg_base::pg::borrow::PgRef::from_raw(v.cast()),
            sift_pg_base::pg::borrow::PgRef::from_raw(bs.cast()),
            sift_pg_base::pg::borrow::PgRef::from_raw(hd.cast()),
            sift_pg_base::pg::borrow::PgRef::from_raw(ho),
        )
    })
}
pub unsafe extern "C" fn sift_agg_step_text(us: i64) -> *mut core::ffi::c_char {
    planner_entry(|| match crate::plan::pb::qual_fuse::step_text_rs(us) {
        crate::plan::pb::qual_fuse::StepText::Static(s) => Ok(s.as_ptr().cast_mut()),
        crate::plan::pb::qual_fuse::StepText::Owned(s) => crate::plan::pb::pg_pstrdup(&s),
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
    (planner_entry(|| unsafe {
        use sift_pg_base::pg::McxtOps as _;
        let payload = sift_pg_base::guard::opt_slice(pl.cast::<u8>(), ln as usize);
        let cx_ref = sift_pg_base::pg::McxtRef::from_raw(cx);
        let out_ref = sift_pg_base::pg::borrow::PgRef::from_raw(o.cast());
        Ok(crate::plan::pb::fuse::json_exc_read_rs(ty, jc, payload, cx_ref, out_ref)? as u64)
    })) as u32
}
pub unsafe extern "C" fn sift_agg_json_exception_raise(
    ty: u32,
    jc: bool,
    pl: *mut core::ffi::c_char,
    ln: u32,
    cx: *mut sift_abi::HostMemCtx,
) {
    planner_entry(|| {
        crate::plan::host::exec::bridge::check_json_cast(pl.cast(), cx.cast(), ty.into(), jc.into(), ln.into())
    })
}
pub unsafe extern "C" fn sift_agg_json_float_int(ty: u32, f: f64, o: *mut u64) -> u32 {
    (planner_entry(|| {
        let (st, val) = crate::plan::pb::qual_fuse::json_float_int_rs(ty, f)?;
        if let Some(v) = val {
            unsafe { *o = v };
        }
        Ok(u64::from(st))
    })) as u32
}
pub unsafe extern "C" fn sift_agg_json_float_int_raise(ty: u32, f: f64) {
    planner_entry(|| crate::plan::host::exec::bridge::check_numeric_cast(ty.into(), f))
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
pub unsafe fn sift_agg_scope_spec_pack(s: *mut sift_abi::handles::ScopeSpec) -> *mut sift_abi::PgList {
    planner_entry(|| crate::plan::pb::range_win::scope_spec_pack_rs(s.cast())).cast()
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_scope_spec_unpack(pk: *mut sift_abi::PgList) -> *mut sift_abi::handles::ScopeSpec {
    planner_entry(|| crate::plan::pb::range_win::scope_spec_unpack_rs(pk.cast_const().cast())).cast()
}
pub unsafe extern "C" fn sift_datebin_raise(s: u32) {
    planner_entry(|| crate::plan::pb::range_win::export_datebin_raise(s))
}
pub unsafe extern "C" fn sift_agg_marker_joins(p: *mut crate::plan::abi::rewrite::CAggPlan) {
    planner_entry(|| {
        crate::plan::pb::scope::marker_joins_rs(unsafe { sift_pg_base::pg::borrow::PgRef::from_raw(p.cast()) })
    })
}
pub unsafe extern "C" fn sift_agg_marker_pack(m: *mut sift_abi::handles::SiftAggMarker) -> *mut sift_abi::PgList {
    planner_entry(|| {
        let out = crate::plan::pb::rollup_markers::marker_pack_rs(unsafe {
            sift_pg_base::pg::borrow::PgRef::from_raw(m.cast())
        })?;
        Ok(out.map_or(core::ptr::null_mut(), sift_pg_base::pg::borrow::PgRef::as_ptr))
    })
    .cast()
}
pub unsafe extern "C" fn sift_agg_marker_unpack(l: *mut sift_abi::PgList) -> *mut sift_abi::handles::SiftAggMarker {
    planner_entry(|| {
        let out = crate::plan::pb::rollup_markers::marker_unpack_rs(unsafe {
            sift_pg_base::pg::borrow::PgListRef::from_raw(l.cast())
        })?;
        Ok(out.map_or(core::ptr::null_mut(), sift_pg_base::pg::borrow::PgRef::as_ptr))
    })
    .cast()
}
pub unsafe extern "C" fn sift_agg_marker_begin(
    s: *mut sift_abi::handles::SiftAggSpec,
    e: *mut sift_abi::PgExecutorState,
    ef: c_int,
) {
    planner_entry(|| unsafe {
        crate::plan::pb::backend::win_scope::scope_summary::bind_marker(
            sift_pg_base::pg::borrow::PgRef::from_raw(s.cast()),
            sift_pg_base::pg::borrow::PgRef::from_raw(e),
            i64::from(ef),
        )
    });
}
pub unsafe fn sift_agg_marker_explain(
    m: *mut sift_abi::handles::SiftAggMarker,
    ix: u32,
    es: *mut sift_abi::PgExplainState,
) {
    planner_entry(|| unsafe {
        crate::plan::pb::backend::win_scope::scope_summary::explain_scope_marker(
            sift_pg_base::pg::borrow::PgRef::from_raw(m.cast()),
            sift_pg_base::pg::borrow::PgRef::from_raw(es),
            u64::from(ix),
        )
    });
}
pub unsafe fn sift_agg_stat_int_span(
    root: *mut sift_abi::HostPlannerInfo,
    v: *const sift_pg_sys::pg::Var,
    ru: bool,
    lo: *mut i64,
    hi: *mut i64,
    ndv: *mut f64,
    isdef: *mut bool,
) -> Result<bool, sift_host::SiftError> {
    let (found, lower, upper, distinct, default) = (crate::plan::pb::cost_share::stat_int_span(root, v.cast(), ru))?;
    unsafe {
        *lo = lower;
        *hi = upper;
        sift_pg_base::guard::write_opt(ndv, distinct);
        sift_pg_base::guard::write_opt(isdef, default);
    }
    Ok(found)
}
pub unsafe fn sift_agg_join_memoize_params_may_raise(
    r: *mut sift_abi::PgNode,
    sh: *mut sift_abi::PgNode,
) -> Result<bool, sift_host::SiftError> {
    unsafe {
        crate::plan::pb::join_safety::join_memoize_params_may_raise_impl(
            sift_pg_base::pg::borrow::PgRef::from_raw(r.cast()),
            sift_pg_base::pg::borrow::PgRef::from_raw(sh),
        )
    }
}
pub unsafe fn sift_agg_tests_split(
    p: *mut crate::plan::abi::rewrite::CAggPlan,
    e: *mut sift_pg_sys::pg::Expr,
) -> Result<*mut sift_pg_sys::pg::Expr, sift_host::SiftError> {
    unsafe {
        let out = crate::plan::pb::join_safety::tests_split_impl(
            sift_pg_base::pg::borrow::PgRef::from_raw(p.cast()),
            sift_pg_base::pg::borrow::PgRef::from_raw(e.cast()),
        )?;
        Ok(out.map_or(core::ptr::null_mut(), sift_pg_base::pg::borrow::PgRef::as_ptr).cast())
    }
}
pub unsafe fn sift_agg_tests_contains_quals(
    p: *mut crate::plan::abi::rewrite::CAggPlan,
    cl: *mut sift_pg_sys::pg::Expr,
    rs: *mut sift_abi::PgNode,
) -> Result<*mut sift_abi::PgList, sift_host::SiftError> {
    unsafe {
        let mut rest = None;
        let out = crate::plan::pb::join_star::tests_contains_quals_rs(
            sift_pg_base::pg::borrow::PgRef::from_raw(p.cast()),
            sift_pg_base::pg::borrow::PgRef::from_raw(cl.cast()),
            &mut rest,
        )?;
        *rs.cast::<*mut sift_abi::PgNode>() =
            rest.map_or(core::ptr::null_mut(), sift_pg_base::pg::borrow::PgRef::as_ptr);
        Ok(out.map_or(core::ptr::null_mut(), sift_pg_base::pg::borrow::PgRef::as_ptr).cast())
    }
}
pub unsafe fn sift_star_lazy_resolve_ios_var(
    ps: *mut sift_pg_sys::pg::PlanState,
    v: *mut sift_pg_sys::pg::Var,
) -> Result<*mut sift_pg_sys::pg::Var, sift_host::SiftError> {
    unsafe {
        let out = crate::plan::pb::backend::jstar_fuse::join_inputs::planned_var(
            sift_pg_base::pg::borrow::PgRef::from_raw(ps),
            sift_pg_base::pg::borrow::PgRef::from_raw(v),
        );
        Ok(out.map_or(core::ptr::null_mut(), sift_pg_base::pg::borrow::PgRef::as_ptr))
    }
}
pub unsafe fn sift_star_lazy_rewrite_ios_expr(
    n: *mut sift_abi::PgNode,
    cx: *mut sift_abi::HostMemCtx,
) -> Result<*mut sift_abi::PgNode, sift_host::SiftError> {
    unsafe {
        let out = crate::plan::pb::join_star::star_lazy_rewrite_ios_mut(
            sift_pg_base::pg::borrow::PgRef::from_raw(n.cast()),
            sift_pg_base::pg::borrow::PgRef::from_raw(cx.cast()),
        )?;
        Ok(out.map_or(core::ptr::null_mut(), sift_pg_base::pg::borrow::PgRef::as_ptr))
    }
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
    unsafe {
        crate::plan::pb::join_star::export_star_lazy_match_keys(
            sift_pg_base::pg::borrow::PgRef::from_raw(ix.cast()),
            sift_pg_base::pg::borrow::PgRef::from_raw(ka),
            sift_pg_base::pg::borrow::PgRef::from_raw(kt),
            sift_pg_base::pg::borrow::PgRef::from_raw(kc),
            sift_pg_base::pg::borrow::PgRef::from_raw(ic),
            sift_pg_base::pg::borrow::PgRef::from_raw(ep),
            of,
            nk,
        )
    }
}
pub unsafe fn sift_star_lazy_match_const_col(
    ix: *mut sift_abi::HostRel,
    c: c_int,
    ie: *mut sift_abi::PgNode,
    sr: u32,
    sq: *mut sift_abi::PgList,
    sk: *mut sift_pg_sys::pg::ScanKeyData,
) -> Result<bool, sift_host::SiftError> {
    unsafe {
        crate::plan::pb::join_star::star_lazy_match_const_col_rs(
            sift_pg_base::pg::borrow::PgRef::from_raw(ix.cast()),
            c,
            sift_pg_base::pg::borrow::PgRef::from_raw(ie),
            sr,
            sift_pg_base::pg::borrow::PgListRef::from_raw(sq.cast()),
            sift_pg_base::pg::borrow::PgRef::from_raw(sk),
        )
    }
}
pub unsafe fn sift_star_lazy_set_index(
    lz: *mut sift_abi::handles::SiftStarLazy,
    ix: *mut sift_abi::HostRel,
    ic: *mut sift_abi::PgNode,
    ep: *mut sift_abi::PgNode,
    nc: c_int,
    cs: *mut sift_pg_sys::pg::ScanKeyData,
    dr: c_int,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        crate::plan::pb::backend::jstar_fuse::join_inputs::lazy_index(
            sift_pg_base::pg::borrow::PgRef::from_raw(lz.cast()),
            sift_pg_base::pg::borrow::PgRef::from_raw(ix.cast()),
            sift_pg_base::pg::borrow::PgRef::from_raw(ic),
            sift_pg_base::pg::borrow::PgRef::from_raw(ep),
            sift_pg_base::pg::borrow::PgRef::from_raw(cs),
            nc,
            dr,
        )
    }
}
pub unsafe fn sift_agg_utc_zone(e: *mut sift_abi::PgNode) -> bool {
    planner_entry(|| {
        crate::plan::pb::qual_fuse::utc_zone_rs(unsafe { sift_pg_base::pg::borrow::PgRef::from_raw(e.cast()) })
    })
}
pub unsafe fn sift_agg_step_open(
    cx: *mut sift_abi::HostMemCtx,
    e: *mut sift_abi::PgNode,
    ri: u32,
    o: *mut sift_abi::handles::SiftAggStep,
    c: *mut sift_abi::PgNode,
) -> Result<bool, sift_host::SiftError> {
    unsafe {
        let mut col = None;
        let ok = crate::plan::pb::qual_fuse::export_step_open(
            sift_pg_base::pg::borrow::PgRef::from_raw(cx),
            sift_pg_base::pg::borrow::PgRef::from_raw(e.cast()),
            sift_pg_base::pg::borrow::PgRef::from_raw(o.cast()),
            &mut col,
            ri,
        )?;
        if ok {
            *c.cast::<*const sift_abi::PgNode>() = col.map_or(core::ptr::null(), |v| v.as_ptr().cast_const().cast());
        }
        Ok(ok)
    }
}
pub unsafe fn sift_agg_win_frame(
    wc: *mut sift_pg_sys::pg::WindowClause,
    rg: *mut sift_abi::PgNode,
    hf: *mut sift_abi::PgNode,
    fr: *mut sift_abi::PgNode,
) -> bool {
    (planner_entry(|| {
        Ok(u64::from(crate::plan::pb::range_win::win_frame_rs(
            wc.cast(),
            unsafe { &mut *rg.cast() },
            unsafe { &mut *hf.cast() },
            fr,
        )))
    })) != 0
}
pub unsafe fn sift_agg_win_rolling_frame(wc: *mut sift_pg_sys::pg::WindowClause, o: *mut sift_abi::PgNode) -> bool {
    planner_entry(|| crate::plan::pb::range_win::win_rolling_frame_rs(wc.cast(), o))
}
pub unsafe fn sift_agg_win_compatible_order(
    wcs: *mut sift_abi::PgList,
    te: *mut sift_abi::PgList,
    bo: *mut sift_abi::PgNode,
) -> bool {
    (planner_entry(|| {
        let (wcs_l, te_l) = unsafe {
            (
                sift_pg_base::pg::borrow::PgListRef::from_raw(wcs.cast()),
                sift_pg_base::pg::borrow::PgListRef::from_raw(te.cast()),
            )
        };
        match crate::plan::pb::range_win::win_compat_order_rs(wcs_l, te_l)? {
            Some(best) => {
                unsafe { *bo.cast::<*const sift_abi::PgNode>() = best };
                Ok(1u64)
            }
            None => Ok(0u64),
        }
    })) != 0
}
pub unsafe fn sift_agg_window_alloc(sp: *mut sift_abi::PgNode, np: c_int, no: c_int, nf: c_int) {
    planner_entry(|| crate::plan::host::exec::bridge::allocate_window(sp, i64::from(np), i64::from(no), i64::from(nf)));
}
pub unsafe fn sift_agg_window_datum(s: *mut sift_abi::PgNode, f: c_int, v: *mut sift_abi::PgNode) -> u64 {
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
    planner_entry(|| crate::plan::host::pg::window_run(cx.cast(), sp, sr.cast(), cy, em, ea))
}
pub unsafe fn sift_agg_window_step(r: *mut sift_abi::PgNode) -> bool {
    planner_entry(|| crate::plan::host::exec::bridge::window_step(r)) != 0
}
pub unsafe fn sift_scope_read_indexes(
    hp: *mut sift_abi::HostRel,
) -> Result<*mut sift_abi::PgList, sift_host::SiftError> {
    Ok((crate::plan::pb::range_win::scope_read_indexes_rs(hp.cast()))?.cast())
}
pub unsafe fn sift_numavg_datum(a: *mut sift_abi::PgNode) -> u64 {
    planner_entry(|| crate::plan::pb::range_win::export_numavg_datum(a))
}
pub unsafe fn sift_agg_scope_union_key_col(
    u: *mut sift_abi::PgNode,
    lg: *mut sift_abi::PgNode,
) -> Result<i16, sift_host::SiftError> {
    Ok(unsafe {
        crate::plan::pb::backend::win_scope::union_column(
            sift_pg_base::pg::borrow::PgRef::from_raw(u.cast()),
            sift_pg_base::pg::borrow::PgRef::from_raw(lg),
        )
    } as i16)
}
pub unsafe fn sift_agg_scope_out_float_sum_has_nan(
    r: *mut sift_abi::PgNode,
    o: *mut sift_abi::HostRelOptInfo,
) -> Result<bool, sift_host::SiftError> {
    unsafe {
        crate::plan::pb::scope::scope_out_float_sum_has_nan_rs(
            sift_pg_base::pg::borrow::PgRef::from_raw(r.cast()),
            sift_pg_base::pg::borrow::PgRef::from_raw(o.cast()),
        )
    }
}
pub unsafe fn sift_agg_marker_take(
    p: *mut crate::plan::abi::rewrite::CAggPlan,
    ri: *mut sift_pg_sys::pg::RestrictInfo,
) -> Result<bool, sift_host::SiftError> {
    unsafe {
        crate::plan::pb::rollup_markers::marker_take_rs(
            sift_pg_base::pg::borrow::PgRef::from_raw(p.cast()),
            sift_pg_base::pg::borrow::PgRef::from_raw(ri),
        )
    }
}
