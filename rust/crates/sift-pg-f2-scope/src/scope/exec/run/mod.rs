pub mod abi;
pub mod core;
pub mod cube;
pub mod dim_fetch;
pub mod exec;
pub mod execution;
pub mod gsets;
pub mod list_cube_dim;
pub mod list_cube_member;
pub mod list_cube_overlay;
pub mod lookup;
mod member_partial;
pub mod member_read;
pub mod pg;
pub mod pg_ops;
pub mod read;
pub mod summary_read;
pub mod time_days;
pub mod time_member;
pub mod topk;
pub mod topk_fetch;
pub mod window;
use crate::f2::scope::common::Datum;
use crate::f2::scope::common::SIFT_SERVE_DELTA_CUBE;
use crate::f2::scope::exec::lookup_prep::LookupState;
use crate::scope::exec::merge::ScopeMerge;
use crate::scope::exec::run::core::{
    apply_period_shift, month_window, scope_key_datum, scope_key_list, verify_member_cover,
};
use crate::scope::exec::run::exec::{add_row, emit_row, list_cube_run, read_summary};
use crate::scope::exec::run::pg::{
    count_index_scan, css_meta, fallback_reason, list_len, list_nth, pg_mcxt_create, planned_key_map,
    reads_own_changes, rel_close, rel_open, release_relation, scope_open_summary, scube_free, scube_none,
    start_memory_tracking, state_tail, tz_is_utc,
};
use crate::scope::store::open::{KeyCodes, OpenScope};
use crate::scope::store::structs::ScopeHandle;
use crate::shared::{CScopeSpec, SiftScopeCubeAccC};
use ::core::ffi::c_void;
use ::core::mem::size_of;
use ::core::ptr;
use abi::SpecView;
use dim_fetch::{collect_active_fks, dim_ext_needed, dim_prepare_common};
use sift_abi::{
    HostMemCtx, HostRel, PgCustomScanState, PgExecutorState, PgExprContext, PgList, SiftErrBuf, SiftStatus,
};
use sift_f2_agg::scope::exec::GRAIN_MONTH;
use sift_f2_agg::scope::exec_ext::{ScopeSpanC, union_window_spans};
use sift_f2_agg::two_scope::ScopeMonthWindowC;
use sift_host::SiftError;
use sift_pg_base::abi::engine::CSiftKeyMap;
use sift_pg_base::pg::RelFields;
use sift_pg_base::zero::FromZeros;
use sift_pg_sys::pg::ExprState;
use topk::topk_run;

#[derive(Copy, Clone)]
struct SavedSource {
    spec: *mut CScopeSpec,
    rel: *mut HostRel,
    km: *mut c_void,
}

struct OpenSource<'a> {
    spec: *mut CScopeSpec,
    rel: *mut HostRel,
    km: *mut c_void,
    sc: Option<OpenScope<'a>>,
    keys: Vec<i64>,
    kr_vals: Vec<*mut Datum>,
    kr_nulls: Vec<*mut bool>,
    keys_read: u64,
    dim_prepared: bool,
    dx: abi::CSiftScopeDimExec,
    dim_ext: abi::CSiftScopeDimExt,
}

impl Default for OpenSource<'_> {
    fn default() -> Self {
        Self {
            spec: ptr::null_mut(),
            rel: ptr::null_mut(),
            km: ptr::null_mut(),
            sc: None,
            keys: Vec::new(),
            kr_vals: Vec::new(),
            kr_nulls: Vec::new(),
            keys_read: 0,
            dim_prepared: false,
            dx: abi::CSiftScopeDimExec { joins: ptr::null_mut(), filters: ptr::null_mut() },
            dim_ext: abi::CSiftScopeDimExt {
                use_ext: false,
                joins: ptr::null_mut(),
                groups: ptr::null_mut(),
                derived: ptr::null_mut(),
                fclause_code: ptr::null_mut(),
                fclause_missing: ptr::null_mut(),
                cur_kr_vals: ptr::null_mut(),
                cur_kr_nulls: ptr::null_mut(),
                w_cur: ptr::null(),
                lookup: ptr::null_mut(),
            },
        }
    }
}

unsafe fn open_nth_source(
    st_ref: &mut PgCustomScanState,
    estate: &mut PgExecutorState,
    saved: SavedSource,
    idx: i32,
    span: ScopeSpanC,
    os: &mut OpenSource<'_>,
) -> Result<bool, SiftError> {
    let st_ptr = ptr::from_mut(st_ref);
    unsafe {
        let st = state_tail(st_ptr);
        let spec_p = list_nth(st.scopes.cast(), idx).cast::<CScopeSpec>();
        let spec = &*spec_p;
        st.spec = spec_p;
        if idx > 0 {
            st.rel = rel_open(spec.relid, spec.is_table)?;
            if saved.km.is_null() {
                st.km = ptr::null_mut();
            } else {
                st.km = planned_key_map(&*st.rel, spec.summary_oid, spec.ord)?.cast();
            }
        } else {
            st.rel = saved.rel;
            st.km = saved.km;
        }
        os.spec = st.spec;
        os.rel = st.rel;
        os.km = st.km;
        st.kr_vals = ptr::null_mut();
        st.kr_nulls = ptr::null_mut();
        let mut ctx: sift_pg_base::abi::engine::CErrCtx = FromZeros::new_zeroed();
        let rid = (*st.rel).oid();
        crate::host::sift_errctx_push(&mut ctx, rid);
        let res = (|| -> Result<bool, SiftError> {
            if reads_own_changes(estate) {
                st.fallback = c"REPEATABLE READ after own DML".as_ptr();
                return Ok(false);
            }
            let cm = css_meta(st_ref);
            let layout = abi::scope_input_layout(spec, cm.nps, -1);
            let rel_ps =
                if layout.ps_key_rel >= 0 { list_nth(cm.ps_list.cast(), layout.ps_key_rel) } else { ptr::null_mut() };
            let Some(kl) = scope_key_list(
                st.key.cast::<ExprState>().as_mut(),
                st.key_type,
                spec.key_array,
                rel_ps.cast::<sift_pg_sys::pg::PlanState>().as_mut(),
                st.km.cast::<CSiftKeyMap>().as_mut(),
                cm.ec.cast::<PgExprContext>().as_mut(),
                spec.nkey_rel_groups,
            )?
            else {
                st.fallback =
                    c"the relations joined to the scope key give more keys than the summary is read for".as_ptr();
                return Ok(false);
            };
            os.keys = kl.keys;
            os.kr_vals = kl.kr_vals;
            os.kr_nulls = kl.kr_nulls;
            let codes = KeyCodes::from_raw(st.km.cast());
            let Some(sc) = scope_open_summary(&*st.rel, spec, codes, &*cm.snap, span, &os.keys)? else {
                return Ok(false);
            };
            let covered = !(spec.has_member_cover || (spec.has_member_rel && !spec.list_cube) || spec.has_cover_probe)
                || {
                    let mut fb = None;
                    let ok = verify_member_cover(
                        st_ref,
                        spec,
                        &sc,
                        codes,
                        st.member_cover.cast::<ExprState>().as_mut(),
                        st.member_cover_type,
                        &os.keys,
                        &mut fb,
                    )?;
                    if let Some(msg) = fb {
                        st.fallback = msg.as_ptr();
                    }
                    ok
                };
            if covered {
                os.sc = Some(sc);
            } else {
                sc.close()?;
            }
            Ok(covered)
        })();
        crate::host::sift_errctx_pop(&mut ctx);
        res
    }
}

unsafe fn read_one_source(
    st_ref: &mut PgCustomScanState,
    w: &ScopeMonthWindowC,
    os: &mut OpenSource<'_>,
) -> Result<bool, SiftError> {
    let st_ptr = ptr::from_mut(st_ref);
    unsafe {
        let st = state_tail(st_ptr);
        let Some(open) = os.sc.as_mut() else { return Ok(false) };
        let saved_keys = st.keys_read;
        let mut ctx: sift_pg_base::abi::engine::CErrCtx = FromZeros::new_zeroed();
        let rid = (*os.rel).oid();
        crate::host::sift_errctx_push(&mut ctx, rid);
        let res = (|| -> Result<bool, SiftError> {
            st.spec = os.spec;
            st.rel = os.rel;
            st.km = os.km;
            st.kr_vals = crate::nullable_mut(&mut os.kr_vals);
            st.kr_nulls = crate::nullable_mut(&mut os.kr_nulls);
            st.keys_read = 0;
            let sp = &*st.spec;
            let ring = if sp.topk { open.load_ring(sp.ring_col)? } else { None };
            let sc: &ScopeHandle = open;
            let mut overflow = false;
            if os.dim_prepared {
                st.dx = os.dx;
                st.dim_ext = os.dim_ext;
                st.dim_ext.w_cur = st.w_cur;
                st.dim_ext.lookup = st.lookup;
                st.dim_ext.cur_kr_vals = ptr::null_mut();
                st.dim_ext.cur_kr_nulls = ptr::null_mut();
            } else {
                st.dim_ext = sift_pg_base::zero::FromZeros::new_zeroed();
                st.dim_ext.w_cur = st.w_cur;
                st.dim_ext.lookup = st.lookup;
                if sp.has_dim_usage || sp.nlookups > 0 {
                    let use_ext = dim_ext_needed(sp) || st.time_grain != GRAIN_MONTH;
                    let rc = dim_prepare_common(
                        st_ref,
                        sp,
                        sc,
                        &mut st.dx,
                        if use_ext { Some(&mut st.dim_ext) } else { None },
                        false,
                        st.query_cx.cast::<HostMemCtx>().as_ref(),
                        &mut st.derived,
                    )?;
                    if rc == 0 {
                        st.fallback = c"dimension values cannot be resolved".as_ptr();
                        st.keys_read = saved_keys;
                        return Ok(false);
                    }
                    overflow = rc < 0;
                }
            }
            st.sc = sc;
            st.member_key_datum = if st.emit_key && sp.by_member && !os.keys.is_empty() {
                scope_key_datum(sp.key_type, st.km.cast::<CSiftKeyMap>().as_mut(), os.keys[0])?
            } else {
                0
            };
            let mode = if sc.is_delta() { SIFT_SERVE_DELTA_CUBE } else { 0 };
            if mode > st.mode {
                st.mode = mode;
            }
            let keys_bound = sp.key_given || sp.key_rel;
            st.nkeys = if keys_bound || sp.topk { os.keys.len() as i64 } else { i64::from(sc.meta().hdr.nkeys) };
            if overflow && sp.nkey_rel_groups > 0 && !sp.by_key {
                st.fallback = c"dimension groups exceed the scope limit".as_ptr();
                st.sc = ptr::null();
                st.keys_read = saved_keys;
                return Ok(false);
            }
            let mut ok = if overflow {
                st.buf_cubes = true;
                st.npending = 0;
                let r1 = read_summary(st_ref, sc, w, &os.keys);
                st.buf_cubes = false;
                let mut ok_ovf = r1?;
                if ok_ovf {
                    let pending = crate::guard::opt_slice(st.pcubes, st.npending.max(0) as usize);
                    ok_ovf = collect_active_fks(sp, pending, &mut st.dim_ext)?
                        && dim_prepare_common(
                            st_ref,
                            sp,
                            sc,
                            &mut st.dx,
                            Some(&mut st.dim_ext),
                            true,
                            st.query_cx.cast::<HostMemCtx>().as_ref(),
                            &mut st.derived,
                        )? == 1;
                }
                let np = st.npending.max(0) as usize;
                let mut emit_res: Result<(), SiftError> = Ok(());
                for i in 0..np {
                    let pc = &*st.pcubes.add(i);
                    if emit_res.is_ok() && ok_ovf && !st.inexact {
                        let (pk, pm) = (*st.pkey.add(i), *st.pmonth.add(i));
                        emit_res = add_row(st_ref, pc, pk, pm);
                    }
                    scube_free(&mut *st.pcubes.add(i));
                }
                emit_res?;
                ok_ovf && !st.inexact
            } else if sp.list_cube {
                list_cube_run(st_ref, sp, sc, w, &os.keys)?
            } else if sp.topk {
                let scan_sp = &*st.scan_spec;
                let mut fb = None;
                let rows = topk_run(
                    st_ref,
                    sp,
                    scan_sp,
                    &*st.rel,
                    sc,
                    st.km.cast::<CSiftKeyMap>().as_mut(),
                    st.limit.cast::<ExprState>().as_mut(),
                    st.offset.cast::<ExprState>().as_mut(),
                    w,
                    &os.keys,
                    ring,
                    &mut st.heap_fetches,
                    &mut fb,
                )?;
                if let Some(msg) = fb {
                    st.fallback = msg.as_ptr();
                }
                if let Some(r) = rows {
                    st.vals = r.vals;
                    st.nulls = r.nulls;
                    st.nrows = r.nrows;
                    st.cap_rows = r.cap;
                    true
                } else {
                    false
                }
            } else {
                read_summary(st_ref, sc, w, &os.keys)?
            };
            if st.keys_read > os.keys_read {
                os.keys_read = st.keys_read;
            }
            st.keys_read = saved_keys;
            st.sc = ptr::null();
            let _ = size_of::<SiftScopeCubeAccC>();
            ok = ok && !st.inexact;
            Ok(ok)
        })();
        crate::host::sift_errctx_pop(&mut ctx);
        res
    }
}

unsafe fn read_open_sources(
    st_ref: &mut PgCustomScanState,
    spec: &CScopeSpec,
    opened: &mut [OpenSource<'_>],
    w: &ScopeMonthWindowC,
) -> Result<bool, SiftError> {
    let st_ptr = ptr::from_mut(st_ref);
    unsafe {
        let st = state_tail(st_ptr);
        let saved = SavedSource { spec: st.spec, rel: st.rel, km: st.km };
        let mut merge = if opened.len() == 1 { None } else { Some(ScopeMerge::new(Some(spec))?) };
        st.merge = merge.as_mut().map_or(ptr::null_mut(), ptr::from_mut);
        st.w_cur = w;
        let mut read = Ok(true);
        for os in opened.iter_mut() {
            read = read_one_source(st_ref, w, os);
            if !matches!(read, Ok(true)) {
                break;
            }
        }
        st.spec = saved.spec;
        st.rel = saved.rel;
        st.km = saved.km;
        st.sc = ptr::null();
        st.merge = ptr::null_mut();
        let ok = read.inspect_err(|_| st.w_cur = ptr::null())?;
        let emitted = match merge {
            Some(merge) if ok => {
                let dset1_meas = merge.dset1_meas();
                st.dset1_meas = dset1_meas;
                merge.emit(|key, month, cube, _| emit_row(&mut *st_ptr, key, month, cube)).and_then(|()| {
                    let scalar = st.spec.as_ref().map(SpecView::new).is_some_and(|v| v.is_scalar());
                    if dset1_meas != -2 && !st.inexact && st.nrows == 0 && scalar {
                        emit_row(st_ref, 0, 0, &*scube_none())?;
                    }
                    Ok(!st.inexact)
                })
            }
            _ => Ok(ok && !st.inexact),
        };
        st.w_cur = ptr::null();
        st.dset1_meas = -1;
        emitted
    }
}

unsafe fn close_sources(
    st_ref: &mut PgCustomScanState,
    saved: SavedSource,
    opened: &mut [OpenSource<'_>],
) -> Result<(), SiftError> {
    let st_ptr = ptr::from_mut(st_ref);
    unsafe {
        let st = state_tail(st_ptr);
        let mut closed = Ok(());
        for os in opened.iter_mut() {
            if let Some(sc) = os.sc.take() {
                if st.from_summary
                    && let Some(summary) = sc.summary()
                {
                    count_index_scan(summary.as_ref())?;
                }
                closed = closed.and(sc.close());
            }
            st.keys_read = st.keys_read.wrapping_add(os.keys_read);
            if !os.rel.is_null() && os.rel != saved.rel {
                rel_close(os.rel);
            }
        }
        st.spec = saved.spec;
        st.rel = saved.rel;
        st.km = saved.km;
        st.sc = ptr::null();
        st.merge = ptr::null_mut();
        st.kr_vals = ptr::null_mut();
        st.kr_nulls = ptr::null_mut();
        closed
    }
}

unsafe fn finish_run(
    st_ref: &mut PgCustomScanState,
    from_summary: bool,
    fallback: Option<&'static ::core::ffi::CStr>,
    open_cx: sift_pg_base::pg::PgMemCtx<'_>,
    period_cx: Option<sift_pg_base::pg::PgMemCtx<'_>>,
    mcxt: sift_pg_base::pg::PgMcxtGuard,
) {
    let st_ptr = ptr::from_mut(st_ref);
    unsafe {
        let st = state_tail(st_ptr);
        st.from_summary = from_summary;
        if let Some(msg) = fallback
            && st.fallback.is_null()
        {
            st.fallback = msg.as_ptr();
        }
        if !st.from_summary && st.fallback.is_null() {
            let spec_v = st.spec.as_ref().map(SpecView::new);
            let has_dist = spec_v.is_some_and(|v| v.has_agg_kind(true));
            let has_minmax = spec_v.is_some_and(|v| v.has_agg_kind(false));
            st.fallback = fallback_reason(st_ptr, has_dist, has_minmax);
        }
        let _ = crate::host::sift_mem_used((&raw mut st.mt).cast());
        drop(mcxt);
        drop(period_cx);
        drop(open_cx);
    }
}

unsafe fn scope_run_impl(st_ref: &mut PgCustomScanState, estate: &mut PgExecutorState) -> Result<(), SiftError> {
    let st_ptr = ptr::from_mut(st_ref);
    unsafe {
        let st = state_tail(st_ptr);
        let spec_p = st.spec;
        let spec = &*spec_p;
        let nperiods = spec.nperiods;
        let nscopes = list_len(st.scopes.cast());
        let months_exact = !spec.by_month
            || spec.month_utc
            || crate::f2::cube::cube::sift_scope_monthmap_tz_safe(spec.month_zoned, tz_is_utc());
        let mcxt = sift_pg_base::pg::PgMcxtGuard::switch(st.rcx);
        let open_cx = pg_mcxt_create(st.rcx.as_ref(), c"sift agg scope open")?;
        let open_cx_raw = open_cx.mcxt().as_ptr();
        let mut period_cx =
            if nperiods > 0 { Some(pg_mcxt_create(st.rcx.as_ref(), c"sift agg scope period")?) } else { None };
        let period_cx_raw = period_cx.as_ref().map_or(st.rcx, |cx| cx.mcxt().as_ptr());
        let mut from_summary = months_exact;
        let mut fallback: Option<&'static ::core::ffi::CStr> = if !from_summary {
            Some(c"the months of the summary are those of UTC, not of the session time zone")
        } else {
            None
        };
        let res = (|| -> Result<(), SiftError> {
            let spec = &*spec_p;
            let _grand_guard = gsets::GrandGsetGuard::enter(spec.gset_flags, open_cx_raw.as_ref());
            start_memory_tracking(st_ptr)?;
            if st.row_cx.is_null() {
                st.row_cx = pg_mcxt_create(st.rcx.as_ref(), c"sift agg scope row")?.into_raw();
            }
            st.started = true;
            let cm = css_meta(st_ref);
            let np = nperiods.max(1) as usize;
            let mut wins = vec![ScopeMonthWindowC::default(); np];
            for (p, win) in wins.iter_mut().enumerate() {
                if !from_summary {
                    break;
                }
                if !month_window(cm.ec.cast::<PgExprContext>().as_mut(), spec, st, p, win)? {
                    fallback = Some(
                        c"the time window has a NULL or infinite bound, or spans more months than the cubes are worth",
                    );
                    from_summary = false;
                }
            }
            if from_summary && nscopes > 0 {
                let span = union_window_spans(&wins);
                let saved = SavedSource { spec: st.spec, rel: st.rel, km: st.km };
                let mut opened: Vec<OpenSource<'_>> = (0..(nscopes as usize)).map(|_| OpenSource::default()).collect();
                let mut nopened = 0usize;
                let _open_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(open_cx_raw);
                let (mut run_res, mut lookup): (Result<(), SiftError>, Option<LookupState>) = (Ok(()), None);
                for (idx, os) in opened.iter_mut().enumerate() {
                    nopened = idx + 1;
                    match open_nth_source(st_ref, estate, saved, idx as i32, span, os) {
                        Ok(true) => {}
                        Ok(false) => {
                            from_summary = false;
                            break;
                        }
                        Err(e) => {
                            run_res = Err(e);
                            from_summary = false;
                            break;
                        }
                    }
                }
                st.spec = saved.spec;
                st.rel = saved.rel;
                st.km = saved.km;
                st.sc = ptr::null();
                if run_res.is_ok() && from_summary && spec.nlookups > 0 {
                    match LookupState::prepare(st_ref, spec) {
                        Err(e) => {
                            run_res = Err(e);
                            from_summary = false;
                        }
                        Ok(None) => {
                            fallback = Some(c"dimension values cannot be resolved");
                            from_summary = false;
                        }
                        Ok(state) => lookup = state,
                    }
                    st.lookup = lookup.as_mut().map_or(ptr::null_mut(), ptr::from_mut);
                }
                if run_res.is_ok() && from_summary && nperiods > 0 {
                    for os in &mut opened[..nopened] {
                        let sp = &*os.spec;
                        if !(sp.has_dim_usage || sp.nlookups > 0) {
                            continue;
                        }
                        let Some(sc) = os.sc.as_deref() else { continue };
                        st.spec = os.spec;
                        let use_ext = dim_ext_needed(sp) || st.time_grain != GRAIN_MONTH;
                        os.dim_ext.lookup = st.lookup;
                        match dim_prepare_common(
                            st_ref,
                            sp,
                            sc,
                            &mut os.dx,
                            if use_ext { Some(&mut os.dim_ext) } else { None },
                            false,
                            st.query_cx.cast::<HostMemCtx>().as_ref(),
                            &mut st.derived,
                        ) {
                            Ok(1) => os.dim_prepared = true,
                            Ok(0) => {
                                fallback = Some(c"dimension values cannot be resolved");
                                from_summary = false;
                                break;
                            }
                            Ok(_) => {}
                            Err(e) => {
                                run_res = Err(e);
                                from_summary = false;
                                break;
                            }
                        }
                    }
                    st.spec = saved.spec;
                }
                if run_res.is_ok() && from_summary {
                    let _period_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(period_cx_raw);
                    for (p, win) in wins.iter().enumerate() {
                        if !from_summary {
                            break;
                        }
                        st.period = p as i32;
                        apply_period_shift(st.scopes.cast::<PgList>().as_ref(), &mut *st.spec, p as i32);
                        match read_open_sources(st_ref, &*spec_p, &mut opened[..nopened], win) {
                            Ok(ok) => from_summary = ok,
                            Err(e) => {
                                run_res = Err(e);
                                from_summary = false;
                                break;
                            }
                        }
                        if let Some(cx) = period_cx.as_mut()
                            && let Err(e) = cx.reset()
                        {
                            run_res = Err(e);
                            from_summary = false;
                            break;
                        }
                    }
                    let spec = &*spec_p;
                    if run_res.is_ok() && from_summary && spec.gset_flags != 0 {
                        let first_sc = opened.first().and_then(|os| os.sc.as_deref());
                        if let Err(e) = gsets::emit_grand_total(st_ref, spec, first_sc) {
                            run_res = Err(e);
                            from_summary = false;
                        } else if st.inexact {
                            from_summary = false;
                        }
                    }
                }
                st.from_summary = from_summary;
                st.lookup = ptr::null_mut();
                st.dim_ext.lookup = ptr::null_mut();
                run_res.and(close_sources(st_ref, saved, &mut opened[..nopened]))?;
            } else if from_summary && nscopes == 0 {
                if spec.gset_flags != 0 {
                    gsets::emit_grand_total(st_ref, spec, None)?;
                } else if SpecView::new(spec).is_scalar() {
                    emit_row(st_ref, 0, 0, &*scube_none())?;
                }
                from_summary = !st.inexact;
            }
            Ok(())
        })();
        if res.is_err() {
            from_summary = false;
        }
        finish_run(st_ref, from_summary, fallback, open_cx, period_cx, mcxt);
        res
    }
}

pub unsafe extern "C" fn sift_rs_scope_run(
    st_ptr: *mut PgCustomScanState,
    estate: *mut PgExecutorState,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    sift_pg_base::ffi_guard!(err, { unsafe { scope_run_impl(&mut *st_ptr, &mut *estate) } })
}
