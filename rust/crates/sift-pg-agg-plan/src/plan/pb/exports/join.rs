use crate::pg::{NodeOpt, PlanRelOpt};
use crate::plan::host::exec::bridge;
use crate::plan::pb::exports::*;
use crate::plan::pb::{fuse, qual_fuse};
use sift_abi::{PgList, PgNode};
use sift_host::SiftError;
use sift_pg_agg_abi::agg::CSiftAggSpec;
use sift_pg_base::pg::borrow::{PgListRef, PgRef, PgRefOpt};
use sift_pg_base::pg::{McxtOps, McxtRef};
use sift_pg_sys::pg as sys;
pub unsafe extern "C" fn sift_agg_fuse_describe(
    ar: *mut sift_abi::handles::SiftAggFuseArm,
    rl: *mut sift_abi::HostRel,
    tb: bool,
    s: *mut sift_abi::handles::SiftAggSpec,
) {
    planner_entry(|| unsafe {
        fuse::fuse_describe_rs(PgRef::from_raw(ar.cast()), PgRef::from_raw(rl.cast()), tb, PgRef::from_raw(s.cast()))
    })
}
pub unsafe extern "C" fn sift_agg_fuse_prep_pass(
    c: *mut sift_abi::handles::SiftAggFuseCohort,
    ar: *mut sift_abi::handles::SiftAggScanArm,
    ps: *mut sys::PlanState,
    cx: *mut sift_abi::HostMemCtx,
    sr: *mut sift_abi::handles::SiftAggScanSrc,
    ip: bool,
    nk: *mut i32,
) -> *mut sys::ScanKeyData {
    planner_entry(|| unsafe {
        let out = fuse::fuse_prep_pass_rs(
            PgRef::from_raw(c.cast()),
            PgRef::from_raw(ar.cast()),
            PgRef::from_raw(ps),
            PgRef::from_raw(cx),
            PgRef::from_raw(sr.cast()),
            ip,
            &mut *nk,
        )?;
        Ok(out.map_or(core::ptr::null_mut(), PgRef::as_ptr))
    })
}
pub unsafe extern "C" fn sift_agg_resolve_tz(nm: *mut core::ffi::c_char) -> *mut PgNode {
    planner_entry(|| crate::plan::host::pg::timezone(nm.cast())).cast()
}
pub unsafe extern "C" fn sift_agg_calendar_step(e: *mut PgNode, ri: u32, c: *mut PgNode, lc: *mut bool) -> i64 {
    let (step, col, local) = planner_entry(|| qual_fuse::calendar_step_rs(unsafe { PgRef::from_raw(e.cast()) }, ri));
    if step > 0 {
        unsafe {
            *c.cast::<*const PgNode>() = col.map_or(core::ptr::null(), |v| v.as_ptr().cast_const().cast());
            *lc.cast::<bool>() = local;
        }
    }
    step
}
pub unsafe extern "C" fn sift_agg_step_text(us: i64) -> *mut core::ffi::c_char {
    planner_entry(|| match qual_fuse::step_text_rs(us) {
        qual_fuse::StepText::Static(s) => Ok(s.as_ptr().cast_mut()),
        qual_fuse::StepText::Owned(s) => sift_pg_base::pg::gateway::pstrdup_checked(&s),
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
    planner_entry(|| unsafe {
        let payload = sift_pg_base::guard::opt_slice(pl.cast::<u8>(), ln as usize);
        let (status, value) = McxtRef::from_raw(cx).switch(|| bridge::extract_json(payload, ty, jc))?;
        if status == crate::plan::consts::SAGG_JX_VALUE_ID {
            o.cast::<bridge::SiftAggJsonValue>().write(value);
        }
        Ok(status)
    })
}
pub unsafe extern "C" fn sift_agg_json_exception_raise(
    ty: u32,
    jc: bool,
    pl: *mut core::ffi::c_char,
    ln: u32,
    cx: *mut sift_abi::HostMemCtx,
) {
    planner_entry(|| unsafe {
        let payload = sift_pg_base::guard::opt_slice(pl.cast::<u8>(), ln as usize);
        McxtRef::from_raw(cx).switch(|| bridge::check_json_cast(payload, ty, jc))
    })
}
pub unsafe extern "C" fn sift_agg_json_float_int(ty: u32, f: f64, o: *mut u64) -> u32 {
    (planner_entry(|| {
        let (st, val) = qual_fuse::json_float_int_rs(ty, f)?;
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
    r: NodeOpt<'_>,
    t: NodeOpt<'_>,
    rs: c_int,
    an: bool,
    o: NodeOpt<'_>,
) -> Result<bool, SiftError> {
    let root = crate::plan::pb::planner_root(r);
    let values = crate::plan::pb::range::range_join_list_vals(root, crate::plan::pb::typed(t), rs, an)?;
    let list = values.map_or(ptr::null_mut(), |values| values.as_ptr().cast());
    unsafe { *o.as_ptr().cast::<*mut PgNode>() = list };
    Ok(values.is_some())
}
pub unsafe extern "C" fn sift_agg_range_join_periods(
    r: *mut sift_abi::HostPlannerInfo,
    l: *mut sift_abi::HostRelOptInfo,
    s: *mut PgNode,
    ao: *mut i16,
    cb: crate::plan::pb::range_win::PeriodCost,
    cx: *mut sift_abi::HostMemCtx,
    wd: *mut f64,
    cs: *mut f64,
) -> bool {
    planner_entry(|| {
        // SAFETY: the C caller passes the planner state, one of its relations, a spec or NULL and a callback.
        let (root, rel, spec, cx) = unsafe {
            (PgRef::from_raw(r), PgRef::from_raw(l), s.cast::<CSiftAggSpec>().as_ref(), PgRef::from_raw(cx.cast()))
        };
        let Some(spec) = spec else {
            return Ok(false);
        };
        let Some(periods) = crate::plan::pb::range_win::range_join_periods_rs(root, rel, spec, cb, cx)? else {
            return Ok(false);
        };
        // SAFETY: each out-parameter is NULL or points to a value of its type.
        unsafe {
            if !ao.is_null() {
                core::ptr::write_unaligned(ao, periods.att);
            }
            if !wd.is_null() {
                core::ptr::write_unaligned(wd, periods.window_days);
            }
            if !cs.is_null() {
                core::ptr::write_unaligned(cs, periods.cost);
            }
        }
        Ok(true)
    })
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_scope_spec_unpack(pk: *mut PgList) -> *mut sift_abi::handles::ScopeSpec {
    planner_entry(|| {
        let packed = unsafe { sift_pg_base::pg::borrow::PgListRef::from_raw(pk.cast()) };
        let spec = crate::plan::pb::range_win::scope_spec_unpack_rs(packed)?;
        sift_pg_base::pg::mem::alloc_slice_current(&[spec])
    })
    .cast()
}
pub unsafe extern "C" fn sift_datebin_raise(s: u32) {
    planner_entry(|| crate::plan::pb::range_win::export_datebin_raise(s))
}
pub unsafe extern "C" fn sift_agg_marker_pack(m: *mut sift_abi::handles::SiftAggMarker) -> *mut PgList {
    planner_entry(|| {
        let out = crate::plan::pb::rollup_markers::marker_pack_rs(unsafe { PgRef::from_raw(m.cast()) })?;
        Ok(out.map_or(core::ptr::null_mut(), PgRef::as_ptr))
    })
    .cast()
}
pub unsafe extern "C" fn sift_agg_marker_unpack(l: *mut PgList) -> *mut sift_abi::handles::SiftAggMarker {
    planner_entry(|| {
        let out = crate::plan::pb::rollup_markers::marker_unpack_rs(unsafe { PgListRef::from_raw(l.cast()) })?;
        Ok(out.map_or(core::ptr::null_mut(), PgRef::as_ptr))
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
            PgRef::from_raw(s.cast()),
            PgRef::from_raw(e),
            i64::from(ef),
        )
    });
}
pub unsafe fn sift_agg_utc_zone(e: NodeOpt<'_>) -> bool {
    planner_entry(|| qual_fuse::utc_zone_rs(crate::plan::pb::typed(e)))
}
pub unsafe fn sift_agg_win_frame(
    wc: Option<PgRef<'_, sys::WindowClause>>,
    rg: NodeOpt<'_>,
    hf: NodeOpt<'_>,
    fr: NodeOpt<'_>,
) -> bool {
    (planner_entry(|| {
        Ok(u64::from(crate::plan::pb::range_win::win_frame_rs(
            crate::pg::opt_abi(wc),
            unsafe { &mut *rg.as_ptr().cast() },
            unsafe { &mut *hf.as_ptr().cast() },
            fr.as_ptr(),
        )))
    })) != 0
}
pub unsafe fn sift_agg_win_rolling_frame(wc: Option<PgRef<'_, sys::WindowClause>>, o: NodeOpt<'_>) -> bool {
    planner_entry(|| crate::plan::pb::range_win::win_rolling_frame_rs(crate::pg::opt_abi(wc), o))
}
pub unsafe fn sift_agg_window_alloc(sp: NodeOpt<'_>, np: c_int, no: c_int, nf: c_int) {
    planner_entry(|| crate::plan::host::exec::bridge::allocate_window(sp, i64::from(np), i64::from(no), i64::from(nf)));
}
pub unsafe fn sift_agg_window_datum(s: NodeOpt<'_>, f: c_int, v: NodeOpt<'_>) -> u64 {
    planner_entry(|| crate::plan::pb::range_win::win_datum_rs(s, f, v))
}
pub unsafe fn sift_agg_window_open(
    cx: *mut sift_abi::HostMemCtx,
    sp: NodeOpt<'_>,
    sr: *mut sift_abi::handles::SiftAggSource,
    cy: NodeOpt<'_>,
    em: NodeOpt<'_>,
    ea: NodeOpt<'_>,
) -> *mut PgNode {
    planner_entry(|| unsafe {
        crate::plan::host::pg::window_run(PgRef::from_raw(cx.cast()), sp, PgRef::from_raw(sr.cast()), cy, em, ea)
    })
}
pub unsafe fn sift_agg_window_step(r: NodeOpt<'_>) -> bool {
    planner_entry(|| crate::plan::host::exec::bridge::window_step(r)) != 0
}
pub unsafe fn sift_scope_read_indexes(hp: &sift_abi::HostRel) -> Result<*mut PgList, SiftError> {
    Ok((crate::plan::pb::range_win::scope_read_indexes_rs(hp))?.cast())
}
pub unsafe fn sift_numavg_datum(a: NodeOpt<'_>) -> u64 {
    planner_entry(|| crate::plan::pb::range_win::export_numavg_datum(a))
}
pub unsafe fn sift_agg_scope_union_key_col(u: NodeOpt<'_>, lg: NodeOpt<'_>) -> Result<i16, SiftError> {
    Ok(crate::plan::pb::backend::win_scope::union_column(crate::plan::pb::typed(u), lg) as i16)
}
pub unsafe fn sift_agg_scope_out_float_sum_has_nan(r: NodeOpt<'_>, o: PlanRelOpt<'_>) -> Result<bool, SiftError> {
    crate::plan::pb::scope::scope_out_float_sum_has_nan_rs(crate::plan::pb::typed(r), crate::plan::pb::sys_ref(o))
}
