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
pub extern "C" fn sift_agg_fuse_describe(
    ar: Option<PgRef<'_, sift_abi::handles::SiftAggFuseArm>>,
    rl: Option<PgRef<'_, sift_abi::HostRel>>,
    tb: bool,
    s: Option<PgRef<'_, sift_abi::handles::SiftAggSpec>>,
) {
    let (Some(ar), Some(s)) = (ar, s) else { return };
    planner_entry(|| unsafe {
        fuse::fuse_describe_rs(
            &mut *ar.as_ptr().cast(),
            sift_pg_base::pg::planner::live(rl.as_ptr())?,
            tb,
            &*s.as_ptr().cast(),
        )
    })
}
pub extern "C" fn sift_agg_fuse_prep_pass(
    c: Option<PgRef<'_, sift_abi::handles::SiftAggFuseCohort>>,
    ar: Option<PgRef<'_, sift_abi::handles::SiftAggScanArm>>,
    ps: Option<PgRef<'_, sys::PlanState>>,
    cx: Option<PgRef<'_, sift_abi::HostMemCtx>>,
    sr: Option<PgRef<'_, sift_abi::handles::SiftAggScanSrc>>,
    ip: bool,
    nk: Option<&mut i32>,
) -> Option<PgRef<'static, sys::ScanKeyData>> {
    let nk = nk?;
    let raw = planner_entry(|| unsafe {
        let (c, ar, sr) = (
            PgRef::from_raw(c.as_ptr().cast()),
            PgRef::from_raw(ar.as_ptr().cast()),
            PgRef::from_raw(sr.as_ptr().cast()),
        );
        Ok(fuse::fuse_prep_pass_rs(c, ar, ps, cx, sr, ip, nk)?.as_ptr())
    });
    unsafe { PgRef::from_raw(raw) }
}
pub extern "C" fn sift_agg_resolve_tz(nm: Option<PgRef<'_, core::ffi::c_char>>) -> NodeOpt<'static> {
    unsafe { PgRef::from_raw(planner_entry(|| crate::plan::host::pg::timezone(nm.as_ptr().cast())).cast()) }
}
pub extern "C" fn sift_agg_calendar_step(
    e: crate::plan::pb::Expr<'_>,
    ri: u32,
    c: Option<&mut *const sys::Var>,
    lc: Option<&mut bool>,
) -> i64 {
    let (step, col, local) = planner_entry(|| qual_fuse::calendar_step_rs(e, ri));
    if step > 0 {
        c.map(|c| *c = col.as_ptr().cast_const());
        lc.map(|lc| *lc = local);
    }
    step
}
pub extern "C" fn sift_agg_step_text(us: i64) -> Option<PgRef<'static, core::ffi::c_char>> {
    let raw = planner_entry(|| match qual_fuse::step_text_rs(us) {
        qual_fuse::StepText::Static(s) => Ok(s.as_ptr().cast_mut()),
        qual_fuse::StepText::Owned(s) => sift_pg_base::pg::gateway::pstrdup_checked(&s),
    });
    unsafe { PgRef::from_raw(raw) }
}
pub extern "C" fn sift_agg_json_exception_read(
    ty: u32,
    jc: bool,
    pl: Option<PgRef<'_, core::ffi::c_char>>,
    ln: u32,
    cx: Option<McxtRef<'_>>,
    o: Option<PgRef<'_, sift_abi::handles::SiftAggJsonValue>>,
) -> u32 {
    let Some(cx) = cx else { return 0 };
    planner_entry(|| unsafe {
        let payload = sift_pg_base::guard::opt_slice(pl.as_ptr().cast::<u8>(), ln as usize);
        let (status, value) = cx.switch(|| bridge::extract_json(payload, ty, jc))?;
        if status == crate::plan::consts::SAGG_JX_VALUE_ID {
            o.map(|o| o.as_ptr().cast::<bridge::SiftAggJsonValue>().write(value));
        }
        Ok(status)
    })
}
pub extern "C" fn sift_agg_json_exception_raise(
    ty: u32,
    jc: bool,
    pl: Option<PgRef<'_, core::ffi::c_char>>,
    ln: u32,
    cx: Option<McxtRef<'_>>,
) {
    let Some(cx) = cx else { return };
    planner_entry(|| unsafe {
        let payload = sift_pg_base::guard::opt_slice(pl.as_ptr().cast::<u8>(), ln as usize);
        cx.switch(|| bridge::check_json_cast(payload, ty, jc))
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
pub extern "C" fn sift_agg_json_float_int_raise(ty: u32, f: f64) {
    planner_entry(|| crate::plan::host::exec::bridge::check_numeric_cast(ty.into(), f))
}
pub unsafe extern "C" fn sift_agg_range_join_periods(
    r: *mut sift_abi::HostPlannerInfo,
    l: *mut sift_abi::HostRelOptInfo,
    s: Option<&CSiftAggSpec>,
    ao: *mut i16,
    cb: crate::plan::pb::range_win::PeriodCost,
    cx: *mut sift_abi::HostMemCtx,
    wd: *mut f64,
    cs: *mut f64,
) -> bool {
    planner_entry(|| {
        // SAFETY: the C caller passes the planner state, one of its relations, a spec or NULL and a callback.
        let (root, rel, spec, cx) = unsafe { (PgRef::from_raw(r), PgRef::from_raw(l), s, PgRef::from_raw(cx.cast())) };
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
pub extern "C" fn sift_agg_marker_pack(
    m: Option<PgRef<'_, sift_abi::handles::SiftAggMarker>>,
) -> Option<PgRef<'static, PgList>> {
    let raw = planner_entry(|| {
        Ok(crate::plan::pb::rollup_markers::marker_pack_rs(unsafe { PgRef::from_raw(m.as_ptr().cast()) })?.as_ptr())
    });
    unsafe { PgRef::from_raw(raw.cast()) }
}
pub extern "C" fn sift_agg_marker_unpack(
    l: Option<PgRef<'_, PgList>>,
) -> Option<PgRef<'static, sift_abi::handles::SiftAggMarker>> {
    let raw = planner_entry(|| {
        Ok(crate::plan::pb::rollup_markers::marker_unpack_rs(unsafe { PgListRef::from_raw(l.as_ptr().cast()) })?
            .as_ptr())
    });
    unsafe { PgRef::from_raw(raw.cast()) }
}
pub extern "C" fn sift_agg_marker_begin(
    s: Option<PgRef<'_, sift_abi::handles::SiftAggSpec>>,
    e: Option<PgRef<'_, sift_abi::PgExecutorState>>,
    ef: c_int,
) {
    planner_entry(|| unsafe {
        crate::plan::pb::backend::win_scope::scope_summary::bind_marker(
            PgRef::from_raw(s.as_ptr().cast()),
            e,
            i64::from(ef),
        )
    });
}
pub unsafe fn sift_agg_utc_zone(e: NodeOpt<'_>) -> bool {
    planner_entry(|| qual_fuse::utc_zone_rs(crate::plan::pb::typed(e)))
}
pub unsafe fn sift_agg_win_rolling_frame(wc: Option<PgRef<'_, sys::WindowClause>>, o: NodeOpt<'_>) -> bool {
    planner_entry(|| crate::plan::pb::range_win::win_rolling_frame_rs(wc, o))
}
pub unsafe fn sift_agg_window_alloc(sp: NodeOpt<'_>, np: c_int, no: c_int, nf: c_int) {
    planner_entry(|| crate::plan::host::exec::bridge::allocate_window(sp, i64::from(np), i64::from(no), i64::from(nf)));
}
pub unsafe fn sift_agg_window_datum(s: NodeOpt<'_>, f: c_int, v: NodeOpt<'_>) -> u64 {
    planner_entry(|| crate::plan::pb::range_win::win_datum_rs(s, f, v))
}
pub unsafe fn sift_agg_window_step(r: NodeOpt<'_>) -> bool {
    planner_entry(|| crate::plan::host::exec::bridge::window_step(r)) != 0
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
