use crate::pg::{NodeOpt, PlanRelOpt};
use crate::plan::host::exec::bridge;
use crate::plan::pb::exports::*;
use crate::plan::pb::{fuse, qual_fuse};
use sift_abi::PgList;
use sift_host::SiftError;
use sift_pg_agg_abi::agg::CSiftAggSpec;
use sift_pg_base::pg::borrow::{PgListRef, PgRef, PgRefOpt};
use sift_pg_base::pg::{McxtOps, McxtRef};
use sift_pg_sys::pg as sys;
pub extern "C" fn sift_agg_fuse_describe(
    ar: Option<&mut sift_pg_agg_exec::shared::plan::fuse_scope::CSiftAggFuseArm>,
    rl: Option<PgRef<'_, sift_abi::HostRel>>,
    tb: bool,
    s: Option<&CSiftAggSpec>,
) {
    let (Some(ar), Some(rl), Some(s)) = (ar, rl, s) else { return };
    planner_entry(|| fuse::fuse_describe_rs(ar, rl, tb, s))
}
pub extern "C" fn sift_agg_fuse_prep_pass(
    c: NodeOpt<'_>,
    ar: NodeOpt<'_>,
    ps: Option<PgRef<'_, sys::PlanState>>,
    cx: Option<PgRef<'_, sift_abi::HostMemCtx>>,
    sr: NodeOpt<'_>,
    ip: bool,
    nk: Option<&mut i32>,
) -> *mut sys::ScanKeyData {
    let Some(nk) = nk else { return core::ptr::null_mut() };
    planner_entry(|| Ok(fuse::fuse_prep_pass_rs(c, ar, ps, cx, sr, ip, nk)?.as_ptr()))
}
pub extern "C" fn sift_agg_resolve_tz(nm: Option<PgRef<'_, core::ffi::c_char>>) -> *mut sift_abi::PgNode {
    planner_entry(|| crate::plan::host::pg::timezone(nm.as_ptr().cast())).cast()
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
pub extern "C" fn sift_agg_step_text(us: i64) -> *mut core::ffi::c_char {
    planner_entry(|| match qual_fuse::step_text_rs(us) {
        qual_fuse::StepText::Static(s) => Ok(s.as_ptr().cast_mut()),
        qual_fuse::StepText::Owned(s) => sift_pg_base::pg::gateway::pstrdup_checked(&s),
    })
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
pub extern "C" fn sift_agg_range_join_periods(
    r: PlanRootOpt<'_>,
    l: PlanRelOpt<'_>,
    s: Option<&CSiftAggSpec>,
    ao: Option<&mut i16>,
    cb: crate::plan::pb::range_win::PeriodCost,
    cx: Option<PgRef<'_, sift_abi::HostMemCtx>>,
    wd: Option<&mut f64>,
    cs: Option<&mut f64>,
) -> bool {
    planner_entry(|| {
        let Some(spec) = s else {
            return Ok(false);
        };
        let Some(periods) = crate::plan::pb::range_win::range_join_periods_rs(r, l, spec, cb, opt_abi(cx))? else {
            return Ok(false);
        };
        if let Some(ao) = ao {
            *ao = periods.att;
        }
        if let Some(wd) = wd {
            *wd = periods.window_days;
        }
        if let Some(cs) = cs {
            *cs = periods.cost;
        }
        Ok(true)
    })
}
#[unsafe(no_mangle)]
pub extern "C" fn sift_agg_scope_spec_unpack(pk: PgListRef<'_, sys::Node>) -> *mut sift_abi::handles::ScopeSpec {
    planner_entry(|| {
        let spec = crate::plan::pb::range_win::scope_spec_unpack_rs(pk)?;
        sift_pg_base::pg::mem::alloc_slice_current(&[spec])
    })
    .cast()
}
pub extern "C" fn sift_datebin_raise(s: u32) {
    planner_entry(|| crate::plan::pb::range_win::export_datebin_raise(s))
}
pub extern "C" fn sift_agg_marker_pack(m: NodeOpt<'_>) -> *mut PgList {
    planner_entry(|| Ok(crate::plan::pb::rollup_markers::marker_pack_rs(m)?.as_ptr().cast()))
}
pub extern "C" fn sift_agg_marker_unpack(l: PgListRef<'_, sys::Node>) -> *mut sift_abi::handles::SiftAggMarker {
    planner_entry(|| Ok(crate::plan::pb::rollup_markers::marker_unpack_rs(l)?.as_ptr().cast()))
}
pub extern "C" fn sift_agg_marker_begin(
    s: Option<PgRef<'_, sift_abi::handles::SiftAggSpec>>,
    e: Option<PgRef<'_, sift_abi::PgExecutorState>>,
    ef: c_int,
) {
    planner_entry(|| {
        crate::plan::pb::backend::win_scope::scope_summary::bind_marker(crate::pg::opt_abi(s), e, i64::from(ef))
    });
}
pub fn sift_agg_utc_zone(e: NodeOpt<'_>) -> bool {
    planner_entry(|| qual_fuse::utc_zone_rs(crate::plan::pb::typed(e)))
}
pub fn sift_agg_win_rolling_frame(wc: Option<PgRef<'_, sys::WindowClause>>, o: NodeOpt<'_>) -> bool {
    planner_entry(|| crate::plan::pb::range_win::win_rolling_frame_rs(wc, o))
}
pub fn sift_agg_window_alloc(sp: NodeOpt<'_>, np: c_int, no: c_int, nf: c_int) {
    planner_entry(|| crate::plan::host::exec::bridge::allocate_window(sp, i64::from(np), i64::from(no), i64::from(nf)));
}
pub fn sift_agg_window_datum(s: NodeOpt<'_>, f: c_int, v: NodeOpt<'_>) -> u64 {
    planner_entry(|| crate::plan::pb::range_win::win_datum_rs(s, f, v))
}
pub fn sift_agg_window_step(r: NodeOpt<'_>) -> bool {
    planner_entry(|| crate::plan::host::exec::bridge::window_step(r)) != 0
}
pub fn sift_numavg_datum(a: NodeOpt<'_>) -> u64 {
    planner_entry(|| crate::plan::pb::range_win::export_numavg_datum(a))
}
pub fn sift_agg_scope_union_key_col(u: NodeOpt<'_>, lg: NodeOpt<'_>) -> Result<i16, SiftError> {
    Ok(crate::plan::pb::backend::win_scope::union_column(crate::plan::pb::typed(u), lg) as i16)
}
pub fn sift_agg_scope_out_float_sum_has_nan(r: NodeOpt<'_>, o: PlanRelOpt<'_>) -> Result<bool, SiftError> {
    crate::plan::pb::scope::scope_out_float_sum_has_nan_rs(crate::plan::pb::typed(r), crate::plan::pb::sys_ref(o))
}
