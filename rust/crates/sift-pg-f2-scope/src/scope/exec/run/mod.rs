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
use crate::f2::scope::common::SIFT_SERVE_DELTA_CUBE;
use crate::f2::scope::exec::lookup_prep::LookupState;
use crate::scope::exec::merge::ScopeMerge;
use crate::scope::exec::run::core::{
    apply_period_shift, month_window, scope_key_datum, scope_key_list, verify_member_cover,
};
use crate::scope::exec::run::exec::{add_row, emit_row, list_cube_run, read_summary};
use crate::scope::exec::run::pg::{
    count_index_scan, fallback_reason, list_len, list_nth, pg_mcxt_create, planned_key_map, reads_own_changes,
    rel_close, rel_open, release_relation, scope_open_summary, scube_free, scube_none, start_memory_tracking,
    state_tail, tz_is_utc,
};
use crate::scope::store::open::{KeyCodes, OpenScope};
use crate::scope::store::structs::ScopeHandle;
use crate::shared::CScopeSpec;
use ::core::ffi::c_void;
use ::core::ptr;
use abi::SpecView;
use dim_fetch::{collect_active_fks, dim_ext_needed, dim_prepare_common};
use sift_abi::{HostMemCtx, HostRel, PgCustomScanState, PgExecutorState, PgList, SiftErrBuf, SiftStatus};
use sift_f2_agg::scope::exec::GRAIN_MONTH;
use sift_f2_agg::scope::exec_ext::{ScopeSpanC, union_window_spans};
use sift_f2_agg::two_scope::ScopeMonthWindowC;
use sift_host::SiftError;
use sift_pg_base::abi::engine::CSiftKeyMap;
use sift_pg_base::pg::RelFields;
use sift_pg_base::pg::executor::Executor;
use sift_pg_base::zero::FromZeros;
use sift_pg_sys::pg::ExprState;
use topk::topk_run;

#[derive(Copy, Clone)]
struct SavedSource {
    spec: *mut CScopeSpec,
    rel: *mut HostRel,
    km: *mut c_void,
}

impl SavedSource {
    fn restore(self, st: &mut abi::CScopeStateTail) {
        st.spec = self.spec;
        st.rel = self.rel;
        st.km = self.km;
        st.sc = ptr::null();
    }
}

impl abi::CScopeStateTail {
    // The open source keeps the selected row alive through emission.
    unsafe fn set_key_row(&mut self, row: Option<window::KrRow<'_>>) {
        self.cur_kr_vals = row.map_or(ptr::null_mut(), |r| r.vals.as_ptr().cast_mut());
        self.cur_kr_nulls = row.map_or(ptr::null_mut(), |r| r.nulls.as_ptr().cast_mut());
        self.dim_ext.cur_kr_vals = self.cur_kr_vals;
        self.dim_ext.cur_kr_nulls = self.cur_kr_nulls;
    }
}

struct OpenSource<'a> {
    spec: *mut CScopeSpec,
    rel: *mut HostRel,
    km: *mut c_void,
    sc: Option<OpenScope<'a>>,
    inputs: window::ScopeKeyListOut,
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
            inputs: Default::default(),
            keys_read: 0,
            dim_prepared: false,
            dx: abi::CSiftScopeDimExec { joins: ptr::null_mut(), filters: ptr::null_mut() },
            dim_ext: FromZeros::new_zeroed(),
        }
    }
}

unsafe fn open_nth_source<'a>(
    st_ref: &mut PgCustomScanState,
    estate: &'a PgExecutorState,
    saved: SavedSource,
    idx: i32,
    span: ScopeSpanC,
    os: &mut OpenSource<'a>,
) -> Result<bool, SiftError> {
    unsafe {
        let (st, mut cm) = pg::scan_parts(st_ref);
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
        let mut ctx: sift_pg_base::abi::engine::CErrCtx = FromZeros::new_zeroed();
        let rel = st.rel.as_ref().ok_or_else(|| SiftError::invariant("missing scope relation"))?;
        let rid = rel.oid();
        crate::host::sift_errctx_push(&mut ctx, rid);
        let res = (|| -> Result<bool, SiftError> {
            if reads_own_changes(estate) {
                st.fallback = c"REPEATABLE READ after own DML".as_ptr();
                return Ok(false);
            }
            let layout = abi::scope_input_layout(spec, cm.nps, -1);
            let ec = cm.ec;
            let Some(kl) = scope_key_list(
                st.key.cast::<ExprState>().as_mut(),
                st.key_type,
                spec.key_array,
                cm.child(layout.ps_key_rel),
                km.as_deref_mut(),
                ec,
                spec.nkey_rel_groups,
            )?
            else {
                st.fallback =
                    c"the relations joined to the scope key give more keys than the summary is read for".as_ptr();
                return Ok(false);
            };
            os.inputs = kl;
            let codes = KeyCodes::from_raw(st.km.cast());
            let snap = estate.snapshot().ok_or_else(|| SiftError::invariant("missing scope snapshot"))?;
            let Some(sc) = scope_open_summary(rel, spec, codes, snap, span, &os.inputs.keys)? else {
                return Ok(false);
            };
            let covered = !(spec.has_member_cover || (spec.has_member_rel && !spec.list_cube) || spec.has_cover_probe)
                || {
                    let mut fb = None;
                    let ok = verify_member_cover(
                        &mut cm,
                        spec,
                        &sc,
                        codes,
                        st.member_cover.cast::<ExprState>().as_mut(),
                        st.member_cover_type,
                        &os.inputs.keys,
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

unsafe fn prepare_dimensions(
    scan: &mut PgCustomScanState,
    spec: &CScopeSpec,
    scope: &ScopeHandle,
    use_ext: bool,
    retry: bool,
) -> Result<i32, SiftError> {
    let st = unsafe { state_tail(scan) };
    let (mut dx, mut ext, mut derived) = (st.dx, st.dim_ext, st.derived);
    let cx = unsafe { st.query_cx.cast::<HostMemCtx>().as_ref() };
    let result =
        unsafe { dim_prepare_common(scan, spec, scope, &mut dx, use_ext.then_some(&mut ext), retry, cx, &mut derived) };
    let st = unsafe { state_tail(scan) };
    (st.dx, st.dim_ext, st.derived) = (dx, ext, derived);
    result
}

unsafe fn read_one_source(
    st_ref: &mut PgCustomScanState,
    w: &ScopeMonthWindowC,
    os: &mut OpenSource<'_>,
) -> Result<bool, SiftError> {
    unsafe {
        let Some(open) = os.sc.as_mut() else { return Ok(false) };
        let mut ctx: sift_pg_base::abi::engine::CErrCtx = FromZeros::new_zeroed();
        let rel = os.rel.as_ref().ok_or_else(|| SiftError::invariant("missing scope relation"))?;
        let rid = rel.oid();
        crate::host::sift_errctx_push(&mut ctx, rid);
        let res = (|| -> Result<bool, SiftError> {
            let mut st = state_tail(st_ref);
            let saved_keys = st.keys_read;
            st.spec = os.spec;
            st.rel = os.rel;
            st.km = os.km;
            st.set_key_row(None);
            st.keys_read = 0;
            let sp = &*os.spec;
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
                    let rc = prepare_dimensions(st_ref, sp, sc, use_ext, false)?;
                    st = state_tail(st_ref);
                    if rc == 0 {
                        st.fallback = c"dimension values cannot be resolved".as_ptr();
                        st.keys_read = saved_keys;
                        return Ok(false);
                    }
                    overflow = rc < 0;
                }
            }
            st.sc = sc;
            st.member_key_datum = if st.emit_key && sp.by_member && !os.inputs.keys.is_empty() {
                scope_key_datum(sp.key_type, st.km.cast::<CSiftKeyMap>().as_mut(), os.inputs.keys[0])?
            } else {
                0
            };
            let mode = if sc.is_delta() { SIFT_SERVE_DELTA_CUBE } else { 0 };
            if mode > st.mode {
                st.mode = mode;
            }
            let keys_bound = sp.key_given || sp.key_rel;
            st.nkeys = if keys_bound || sp.topk { os.inputs.keys.len() as i64 } else { i64::from(sc.meta().hdr.nkeys) };
            if overflow && sp.nkey_rel_groups > 0 && !sp.by_key {
                st.fallback = c"dimension groups exceed the scope limit".as_ptr();
                st.sc = ptr::null();
                st.keys_read = saved_keys;
                return Ok(false);
            }
            let mut ok = if overflow {
                st.buf_cubes = true;
                st.npending = 0;
                let r1 = read_summary(sp, st_ref, sc, w, &os.inputs);
                let st = state_tail(st_ref);
                st.buf_cubes = false;
                let mut ok_ovf = r1?;
                let n = st.npending.max(0) as usize;
                let pending = sift_pg_base::guard::opt_slice_mut(st.pcubes, n);
                let keys = crate::guard::opt_slice(st.pkey, n);
                let months = crate::guard::opt_slice(st.pmonth, n);
                if ok_ovf {
                    ok_ovf = collect_active_fks(sp, pending, &mut st.dim_ext)?
                        && prepare_dimensions(st_ref, sp, sc, true, true)? == 1;
                }
                let mut emit_res = Ok(());
                for ((cube, &key), &month) in pending.iter_mut().zip(keys).zip(months) {
                    if emit_res.is_ok() && ok_ovf && !state_tail(st_ref).inexact {
                        emit_res = add_row(st_ref, cube, key, month);
                    }
                    scube_free(cube);
                }
                let st = state_tail(st_ref);
                st.npending = 0;
                emit_res?;
                ok_ovf && !st.inexact
            } else if sp.list_cube {
                list_cube_run(st_ref, sp, sc, w, &os.inputs.keys)?
            } else if sp.topk {
                let scan_sp = &*st.scan_spec;
                let mut fb = None;
                let km = st.km.cast::<CSiftKeyMap>().as_mut();
                let limit = st.limit.cast::<ExprState>().as_mut();
                let offset = st.offset.cast::<ExprState>().as_mut();
                let mut fetches = st.heap_fetches;
                let rows = topk_run(
                    st_ref,
                    sp,
                    scan_sp,
                    rel,
                    sc,
                    km,
                    limit,
                    offset,
                    w,
                    &os.inputs.keys,
                    ring,
                    &mut fetches,
                    &mut fb,
                );
                let st = state_tail(st_ref);
                st.heap_fetches = fetches;
                if let Some(msg) = fb {
                    st.fallback = msg.as_ptr();
                }
                if let Some(r) = rows? {
                    st.vals = r.vals;
                    st.nulls = r.nulls;
                    st.nrows = r.nrows;
                    st.cap_rows = r.cap;
                    true
                } else {
                    false
                }
            } else {
                read_summary(sp, st_ref, sc, w, &os.inputs)?
            };
            let st = state_tail(st_ref);
            if st.keys_read > os.keys_read {
                os.keys_read = st.keys_read;
            }
            st.keys_read = saved_keys;
            st.sc = ptr::null();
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
    unsafe {
        let st = state_tail(st_ref);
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
        let st = state_tail(st_ref);
        saved.restore(st);
        st.merge = ptr::null_mut();
        let ok = read.inspect_err(|_| st.w_cur = ptr::null())?;
        let emitted = match merge {
            Some(merge) if ok => {
                let dset1_meas = merge.dset1_meas();
                st.dset1_meas = dset1_meas;
                merge.emit(|key, month, cube, _| emit_row(st_ref, key, month, cube)).and_then(|()| {
                    let st = state_tail(st_ref);
                    let scalar = SpecView::new(spec).is_scalar();
                    if dset1_meas != -2 && !st.inexact && st.nrows == 0 && scalar {
                        emit_row(st_ref, 0, 0, &*scube_none())?;
                    }
                    Ok(!state_tail(st_ref).inexact)
                })
            }
            _ => Ok(ok && !st.inexact),
        };
        let st = state_tail(st_ref);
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
    unsafe {
        let st = state_tail(st_ref);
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
        let st = state_tail(st_ref);
        saved.restore(st);
        st.merge = ptr::null_mut();
        st.set_key_row(None);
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
    unsafe {
        let st = state_tail(st_ref);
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
            let msg = fallback_reason(st_ref, has_dist, has_minmax);
            state_tail(st_ref).fallback = msg;
        }
        let st = state_tail(st_ref);
        let _ = crate::host::sift_mem_used((&raw mut st.mt).cast());
        drop(mcxt);
        drop(period_cx);
        drop(open_cx);
    }
}

unsafe fn scope_run_impl(st_ref: &mut PgCustomScanState, estate: &PgExecutorState) -> Result<(), SiftError> {
    unsafe {
        let st = state_tail(st_ref);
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
            start_memory_tracking(st_ref)?;
            let (st, cm) = pg::scan_parts(st_ref);
            if st.row_cx.is_null() {
                st.row_cx = pg_mcxt_create(st.rcx.as_ref(), c"sift agg scope row")?.into_raw();
            }
            st.started = true;
            let np = nperiods.max(1) as usize;
            let mut wins = vec![ScopeMonthWindowC::default(); np];
            for (p, win) in wins.iter_mut().enumerate() {
                if !from_summary {
                    break;
                }
                if !month_window(cm.ec, spec, st, p, win)? {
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
                let st = state_tail(st_ref);
                saved.restore(st);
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
                    state_tail(st_ref).lookup = lookup.as_mut().map_or(ptr::null_mut(), ptr::from_mut);
                }
                if run_res.is_ok() && from_summary && nperiods > 0 {
                    for os in &mut opened[..nopened] {
                        let sp = &*os.spec;
                        if !(sp.has_dim_usage || sp.nlookups > 0) {
                            continue;
                        }
                        let Some(sc) = os.sc.as_deref() else { continue };
                        let st = state_tail(st_ref);
                        st.spec = os.spec;
                        let use_ext = dim_ext_needed(sp) || st.time_grain != GRAIN_MONTH;
                        os.dim_ext.lookup = st.lookup;
                        let mut derived = st.derived;
                        let cx = st.query_cx.cast::<HostMemCtx>().as_ref();
                        let result = dim_prepare_common(
                            st_ref,
                            sp,
                            sc,
                            &mut os.dx,
                            if use_ext { Some(&mut os.dim_ext) } else { None },
                            false,
                            cx,
                            &mut derived,
                        );
                        state_tail(st_ref).derived = derived;
                        match result {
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
                    state_tail(st_ref).spec = saved.spec;
                }
                if run_res.is_ok() && from_summary {
                    let _period_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(period_cx_raw);
                    for (p, win) in wins.iter().enumerate() {
                        if !from_summary {
                            break;
                        }
                        let st = state_tail(st_ref);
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
                        } else if state_tail(st_ref).inexact {
                            from_summary = false;
                        }
                    }
                }
                let st = state_tail(st_ref);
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
                from_summary = !state_tail(st_ref).inexact;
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
    sift_pg_base::ffi_guard!(err, { unsafe { scope_run_impl(&mut *st_ptr, &*estate) } })
}
