pub mod abi;
pub mod core;
pub mod cube;
pub mod dim_fetch;
pub mod exec;
pub mod execution;
pub mod gsets;
pub mod list_cube_overlay;
pub mod lookup;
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
use crate::f2::scope::exec::lookup_prep::{
    sift_f2_scope_lookup_free, sift_rs_scope_lookup_prepare,
};
use crate::f2::scope::exec::merge::{
    sift_rs_scope_merge_begin, sift_rs_scope_merge_emit_counted, sift_scope_merge_dset1_meas,
    sift_scope_merge_free,
};
use crate::scope::exec::run::core::{
    apply_period_shift, month_window, scope_key_datum, scope_key_list, switch_cx,
    verify_member_cover,
};
use crate::scope::exec::run::exec::{add_row, emit_row, list_cube_run, read_summary};
use crate::scope::exec::run::pg::{
    css_meta, fallback_reason, list_len, list_nth, pg_mcxt_create, pg_mcxt_delete, pg_mcxt_reset,
    plan_keymap, rel_close, rel_info, rel_open, release_relation, repeatable_read_state,
    scope_close, scope_open_summary, scube_free, scube_none, start_memory_tracking, state_tail,
    tz_is_utc,
};
use crate::shared::{CScopeSpec, SiftScopeCubeAccC};
use ::core::ffi::c_void;
use ::core::mem::size_of;
use ::core::ptr;
use abi::{ScopeViewBorrowed, SpecView};
use dim_fetch::{collect_active_fks, dim_ext_needed, dim_prepare_common};
use sift_abi::{HostMemCtx, HostRel, PgCustomScanState, PgExecutorState, SiftErrBuf, SiftStatus};
use sift_f2_agg::scope::exec::GRAIN_MONTH;
use sift_f2_agg::scope::exec_ext::{ScopeSpanC, union_window_spans};
use sift_f2_agg::two_scope::ScopeMonthWindowC;
use sift_host::SiftError;
use sift_pg_base::zero::FromZeros;
use topk::topk_run;

#[derive(Copy, Clone)]
struct SavedSource {
    spec: *mut CScopeSpec,
    rel: *mut HostRel,
    km: *mut c_void,
}

struct OpenSource {
    spec: *mut CScopeSpec,
    rel: *mut HostRel,
    km: *mut c_void,
    sc: *mut sift_abi::HostScope,
    keys: Vec<i64>,
    kr_vals: Vec<*mut Datum>,
    kr_nulls: Vec<*mut bool>,
    keys_read: u64,
    dim_prepared: bool,
    dx: abi::CSiftScopeDimExec,
    dim_ext: abi::CSiftScopeDimExt,
}

impl Default for OpenSource {
    fn default() -> Self {
        Self {
            spec: ptr::null_mut(),
            rel: ptr::null_mut(),
            km: ptr::null_mut(),
            sc: ptr::null_mut(),
            keys: Vec::new(),
            kr_vals: Vec::new(),
            kr_nulls: Vec::new(),
            keys_read: 0,
            dim_prepared: false,
            dx: abi::CSiftScopeDimExec {
                joins: ptr::null_mut(),
                filters: ptr::null_mut(),
            },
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
    st_ptr: *mut PgCustomScanState,
    estate: *mut PgExecutorState,
    saved: SavedSource,
    idx: i32,
    span: ScopeSpanC,
    os: &mut OpenSource,
) -> Result<bool, SiftError> {
    unsafe {
        let st = state_tail(st_ptr);
        let spec_p = list_nth(st.scopes.cast(), idx).cast::<CScopeSpec>();
        let spec = &*spec_p;
        st.spec = spec_p;
        if idx > 0 {
            st.rel = rel_open(spec.relid, spec.is_table, false)?;
            if saved.km.is_null() {
                st.km = ptr::null_mut();
            } else {
                let mut new_km = ptr::null_mut();
                plan_keymap(spec.summary_oid, st.rel, spec.ord, &mut new_km)?;
                st.km = new_km.cast();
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
        let rid = rel_info(st.rel).1;
        crate::host::sift_errctx_push(&mut ctx, rid);
        let res = (|| -> Result<bool, SiftError> {
            let mut es_ptr = estate.cast();
            let mut rr_dml = 0i64;
            repeatable_read_state(&mut es_ptr, &mut rr_dml)?;
            if rr_dml != 0 {
                st.fallback = c"REPEATABLE READ after own DML".as_ptr();
                return Ok(false);
            }
            let cm = css_meta(st_ptr);
            let layout = abi::scope_input_layout(spec, cm.nps, -1);
            let rel_ps = if layout.ps_key_rel >= 0 {
                list_nth(cm.ps_list.cast(), layout.ps_key_rel)
            } else {
                ptr::null_mut()
            };
            let Some(kl) = scope_key_list(
                st.key.cast(),
                st.key_type,
                spec.key_array,
                rel_ps,
                st.km,
                cm.ec,
                spec.nkey_rel_groups,
            )?
            else {
                st.fallback =
                    c"the relations joined to the scope key give more keys than the summary is read for"
                        .as_ptr();
                return Ok(false);
            };
            os.keys = kl.keys;
            os.kr_vals = kl.kr_vals;
            os.kr_nulls = kl.kr_nulls;
            let sc = scope_open_summary(
                st.rel,
                spec_p.cast(),
                st.km.cast(),
                cm.snap,
                span,
                os.keys.as_ptr(),
                os.keys.len() as u32,
            )?;
            if sc.is_null() {
                return Ok(false);
            }
            os.sc = sc;
            if (spec.has_member_cover || spec.has_member_rel || spec.has_cover_probe)
                && !verify_member_cover(
                    st_ptr,
                    spec,
                    st.rel.cast(),
                    sc,
                    st.km.cast(),
                    cm.snap,
                    st.member_cover.cast(),
                    st.member_cover_type,
                    &os.keys,
                    &mut st.fallback,
                )?
            {
                scope_close(sc);
                os.sc = ptr::null_mut();
                return Ok(false);
            }
            Ok(true)
        })();
        crate::host::sift_errctx_pop(&mut ctx);
        res
    }
}

unsafe fn read_one_source(
    st_ptr: *mut PgCustomScanState,
    w: &ScopeMonthWindowC,
    os: &mut OpenSource,
) -> Result<bool, SiftError> {
    unsafe {
        let st = state_tail(st_ptr);
        let sc = os.sc;
        let saved_keys = st.keys_read;
        let mut ctx: sift_pg_base::abi::engine::CErrCtx = FromZeros::new_zeroed();
        let rid = rel_info(os.rel).1;
        crate::host::sift_errctx_push(&mut ctx, rid);
        let res = (|| -> Result<bool, SiftError> {
            st.spec = os.spec;
            st.rel = os.rel;
            st.km = os.km;
            st.kr_vals = crate::nullable_mut(&mut os.kr_vals);
            st.kr_nulls = crate::nullable_mut(&mut os.kr_nulls);
            st.keys_read = 0;
            let sp = &*st.spec;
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
                        st_ptr,
                        sp,
                        sc,
                        &mut st.dx,
                        if use_ext { Some(&mut st.dim_ext) } else { None },
                        false,
                        st.query_cx.cast(),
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
                scope_key_datum(sp.key_type, st.km.cast(), os.keys[0])?
            } else {
                0
            };
            let mode = crate::f2::scope::store::delta::serve::sift_f2_scope_mode(sc);
            if mode > st.mode {
                st.mode = mode;
            }
            let sv = ScopeViewBorrowed::from_scope(sc);
            let keys_bound = sp.key_given || sp.key_rel;
            st.nkeys = if keys_bound || sp.topk {
                os.keys.len() as i64
            } else {
                i64::from(sv.nkeys())
            };
            if overflow && sp.nkey_rel_groups > 0 && !sp.by_key {
                st.fallback = c"dimension groups exceed the scope limit".as_ptr();
                st.sc = ptr::null_mut();
                st.keys_read = saved_keys;
                return Ok(false);
            }
            let mut ok = if overflow {
                st.buf_cubes = true;
                st.npending = 0;
                let r1 = read_summary(st_ptr, sc, w, &os.keys);
                st.buf_cubes = false;
                let mut ok_ovf = r1?;
                if ok_ovf {
                    let pending = crate::guard::opt_slice(st.pcubes, st.npending.max(0) as usize);
                    ok_ovf = collect_active_fks(sp, pending, &mut st.dim_ext)?
                        && dim_prepare_common(
                            st_ptr,
                            sp,
                            sc,
                            &mut st.dx,
                            Some(&mut st.dim_ext),
                            true,
                            st.query_cx.cast(),
                            &mut st.derived,
                        )? == 1;
                }
                let np = st.npending.max(0) as usize;
                let mut emit_res: Result<(), SiftError> = Ok(());
                for i in 0..np {
                    let pc = &*st.pcubes.add(i);
                    if emit_res.is_ok() && ok_ovf && !st.inexact {
                        let (pk, pm) = (*st.pkey.add(i), *st.pmonth.add(i));
                        emit_res = add_row(st_ptr, pc, pk, pm);
                    }
                    scube_free(st.pcubes.add(i));
                }
                emit_res?;
                ok_ovf && !st.inexact
            } else if sp.list_cube {
                list_cube_run(st_ptr, sc, w, &os.keys)?
            } else if sp.topk {
                let scan_sp = &*st.scan_spec;
                topk_run(
                    st_ptr,
                    sp,
                    scan_sp,
                    st.rel,
                    sc,
                    st.km,
                    st.limit,
                    st.offset,
                    w,
                    &os.keys,
                    &mut st.vals,
                    &mut st.nulls,
                    &mut st.nrows,
                    &mut st.cap_rows,
                    &mut st.heap_fetches,
                    &mut st.fallback,
                )?
            } else {
                read_summary(st_ptr, sc, w, &os.keys)?
            };
            if st.keys_read > os.keys_read {
                os.keys_read = st.keys_read;
            }
            st.keys_read = saved_keys;
            st.sc = ptr::null_mut();
            let _ = size_of::<SiftScopeCubeAccC>();
            ok = ok && !st.inexact;
            Ok(ok)
        })();
        crate::host::sift_errctx_pop(&mut ctx);
        res
    }
}

unsafe fn read_open_sources(
    st_ptr: *mut PgCustomScanState,
    spec: *const sift_abi::handles::SiftAggSpec,
    opened: &mut [OpenSource],
    w: &ScopeMonthWindowC,
) -> Result<bool, SiftError> {
    unsafe {
        let st = state_tail(st_ptr);
        let saved = SavedSource {
            spec: st.spec,
            rel: st.rel,
            km: st.km,
        };
        let mut merge = ptr::null_mut();
        if opened.len() != 1 {
            sift_rs_scope_merge_begin(spec, &mut merge)?;
        }
        st.merge = merge;
        st.w_cur = w;
        let mut ok = true;
        for os in opened.iter_mut() {
            match read_one_source(st_ptr, w, os) {
                Ok(true) => {}
                Ok(false) => {
                    ok = false;
                    break;
                }
                Err(e) => {
                    st.spec = saved.spec;
                    st.rel = saved.rel;
                    st.km = saved.km;
                    st.sc = ptr::null_mut();
                    st.merge = ptr::null_mut();
                    st.w_cur = ptr::null();
                    sift_scope_merge_free(merge.cast());
                    return Err(e);
                }
            }
        }
        st.spec = saved.spec;
        st.rel = saved.rel;
        st.km = saved.km;
        st.sc = ptr::null_mut();
        st.merge = ptr::null_mut();
        st.w_cur = w;
        let res = if ok && !merge.is_null() {
            let d1m = sift_scope_merge_dset1_meas(merge.cast());
            st.dset1_meas = d1m;
            sift_rs_scope_merge_emit_counted(merge.cast(), ptr::null(), st_ptr, ptr::null_mut())
                .and_then(|()| {
                    if d1m != -2
                        && !st.inexact
                        && st.nrows == 0
                        && SpecView::from_ptr(st.spec).is_some_and(|v| v.is_scalar())
                    {
                        emit_row(st_ptr, 0, 0, &*scube_none())?;
                    }
                    Ok(!st.inexact)
                })
        } else {
            if !merge.is_null() {
                sift_scope_merge_free(merge.cast());
            }
            Ok(ok && !st.inexact)
        };
        st.merge = ptr::null_mut();
        st.w_cur = ptr::null();
        st.dset1_meas = -1;
        res
    }
}

unsafe fn close_sources(
    st_ptr: *mut PgCustomScanState,
    saved: SavedSource,
    opened: &mut [OpenSource],
) {
    unsafe {
        let st = state_tail(st_ptr);
        for os in opened.iter_mut() {
            if !os.sc.is_null() {
                if st.from_summary {
                    let sv = ScopeViewBorrowed::from_scope(os.sc);
                    if !sv.raw().summary.is_null() {
                        let _ = release_relation(sv.raw().summary.cast());
                    }
                }
                scope_close(os.sc);
                os.sc = ptr::null_mut();
            }
            st.keys_read = st.keys_read.wrapping_add(os.keys_read);
            if !os.rel.is_null() && os.rel != saved.rel {
                rel_close(os.rel, true, false);
            }
        }
        st.spec = saved.spec;
        st.rel = saved.rel;
        st.km = saved.km;
        st.sc = ptr::null_mut();
        st.merge = ptr::null_mut();
        st.kr_vals = ptr::null_mut();
        st.kr_nulls = ptr::null_mut();
    }
}

unsafe fn finish_run(
    st_ptr: *mut PgCustomScanState,
    from_summary: bool,
    fallback: *const ::core::ffi::c_char,
    open_cx: *mut HostMemCtx,
    period_cx: *mut HostMemCtx,
    old_cx: *mut HostMemCtx,
) {
    let st = unsafe { state_tail(st_ptr) };
    st.from_summary = from_summary;
    if !fallback.is_null() && st.fallback.is_null() {
        st.fallback = fallback;
    }
    if !st.from_summary && st.fallback.is_null() {
        // SAFETY: `st.spec` is a valid `CScopeSpec` pointer when non-null.
        let spec_v = unsafe { SpecView::from_ptr(st.spec) };
        let has_dist = spec_v.is_some_and(|v| v.has_agg_kind(true));
        let has_minmax = spec_v.is_some_and(|v| v.has_agg_kind(false));
        let mut reason = ptr::null();
        let mut eb = SiftErrBuf::uninit_header();
        let _ =
            unsafe { fallback_reason(st_ptr, has_dist, has_minmax, &mut reason, eb.as_mut_ptr()) };
        st.fallback = reason;
    }
    unsafe {
        let _ = crate::host::sift_mem_used((&raw mut st.mt).cast());
        switch_cx(old_cx);
        if !period_cx.is_null() && period_cx != st.rcx {
            pg_mcxt_delete(period_cx);
        }
        if !open_cx.is_null() {
            pg_mcxt_delete(open_cx);
        }
    }
}

unsafe fn scope_run_impl(
    st_ptr: *mut PgCustomScanState,
    estate: *mut PgExecutorState,
) -> Result<(), SiftError> {
    unsafe {
        let st = state_tail(st_ptr);
        let spec_p = st.spec;
        let spec = &*spec_p;
        let nperiods = spec.nperiods;
        let nscopes = list_len(st.scopes.cast());
        let months_exact = !spec.by_month
            || spec.month_utc
            || crate::f2::cube::cube::sift_scope_monthmap_tz_safe(spec.month_zoned, tz_is_utc());
        let old_cx = switch_cx(st.rcx);
        let open_cx = match pg_mcxt_create(st.rcx, c"sift agg scope open".as_ptr()) {
            Ok(cx) => cx,
            Err(e) => {
                switch_cx(old_cx.cast());
                return Err(e);
            }
        };
        let period_cx = if nperiods > 0 {
            match pg_mcxt_create(st.rcx, c"sift agg scope period".as_ptr()) {
                Ok(cx) => cx,
                Err(e) => {
                    switch_cx(old_cx.cast());
                    pg_mcxt_delete(open_cx);
                    return Err(e);
                }
            }
        } else {
            st.rcx
        };
        let mut from_summary = months_exact;
        let mut fallback: *const ::core::ffi::c_char = if !from_summary {
            c"the months of the summary are those of UTC, not of the session time zone".as_ptr()
        } else {
            ptr::null()
        };
        let res = (|| -> Result<(), SiftError> {
            let _grand_guard = gsets::GrandGsetGuard::enter(spec.gset_flags, open_cx);
            start_memory_tracking(st_ptr)?;
            if st.row_cx.is_null() {
                st.row_cx = pg_mcxt_create(st.rcx, c"sift agg scope row".as_ptr())?;
            }
            st.started = true;
            let cm = css_meta(st_ptr);
            let np = nperiods.max(1) as usize;
            let mut wins = vec![ScopeMonthWindowC::default(); np];
            for (p, win) in wins.iter_mut().enumerate() {
                if !from_summary {
                    break;
                }
                let (lo_p, lo_t, hi_p, hi_t) = (
                    st.lo.add(p * spec.nlo as usize),
                    st.lo_type.add(p * spec.nlo as usize),
                    st.hi.add(p * spec.nhi as usize),
                    st.hi_type.add(p * spec.nhi as usize),
                );
                if !month_window(cm.ec, spec, lo_p, lo_t, hi_p, hi_t, win)? {
                    fallback = c"the time window has a NULL or infinite bound, or spans more months than the cubes are worth".as_ptr();
                    from_summary = false;
                }
            }
            if from_summary && nscopes > 0 {
                let span = union_window_spans(&wins);
                let saved = SavedSource {
                    spec: st.spec,
                    rel: st.rel,
                    km: st.km,
                };
                let mut opened: Vec<OpenSource> = (0..(nscopes as usize))
                    .map(|_| OpenSource::default())
                    .collect();
                let mut nopened = 0usize;
                switch_cx(open_cx);
                let mut run_res: Result<(), SiftError> = Ok(());
                for (idx, os) in opened.iter_mut().enumerate() {
                    nopened = idx + 1;
                    match open_nth_source(st_ptr, estate, saved, idx as i32, span, os) {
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
                st.sc = ptr::null_mut();
                if run_res.is_ok() && from_summary && spec.nlookups > 0 {
                    let mut lk_ok = false;
                    match sift_rs_scope_lookup_prepare(
                        st_ptr,
                        spec_p.cast(),
                        &mut st.lookup,
                        &mut lk_ok,
                    ) {
                        Err(e) => {
                            run_res = Err(e);
                            from_summary = false;
                        }
                        Ok(()) if !lk_ok => {
                            fallback = c"dimension values cannot be resolved".as_ptr();
                            from_summary = false;
                        }
                        Ok(()) => {}
                    }
                }
                if run_res.is_ok() && from_summary && nperiods > 0 {
                    for os in &mut opened[..nopened] {
                        let sp = &*os.spec;
                        if !(sp.has_dim_usage || sp.nlookups > 0) {
                            continue;
                        }
                        st.spec = os.spec;
                        let use_ext = dim_ext_needed(sp) || st.time_grain != GRAIN_MONTH;
                        os.dim_ext.lookup = st.lookup;
                        match dim_prepare_common(
                            st_ptr,
                            sp,
                            os.sc,
                            &mut os.dx,
                            if use_ext { Some(&mut os.dim_ext) } else { None },
                            false,
                            st.query_cx.cast(),
                            &mut st.derived,
                        ) {
                            Ok(1) => os.dim_prepared = true,
                            Ok(0) => {
                                fallback = c"dimension values cannot be resolved".as_ptr();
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
                    switch_cx(period_cx);
                    for (p, win) in wins.iter().enumerate() {
                        if !from_summary {
                            break;
                        }
                        st.period = p as i32;
                        apply_period_shift(st.scopes.cast(), st.spec, p as i32);
                        match read_open_sources(st_ptr, spec_p.cast(), &mut opened[..nopened], win)
                        {
                            Ok(ok) => from_summary = ok,
                            Err(e) => {
                                run_res = Err(e);
                                from_summary = false;
                                break;
                            }
                        }
                        if nperiods > 0 {
                            pg_mcxt_reset(period_cx);
                        }
                    }
                    if run_res.is_ok() && from_summary && spec.gset_flags != 0 {
                        let first_sc = opened.first().map_or(ptr::null_mut(), |os| os.sc);
                        if let Err(e) = gsets::emit_grand_total(st_ptr, spec, first_sc) {
                            run_res = Err(e);
                            from_summary = false;
                        } else if st.inexact {
                            from_summary = false;
                        }
                    }
                }
                st.from_summary = from_summary;
                sift_f2_scope_lookup_free(&mut st.lookup);
                st.dim_ext.lookup = ptr::null_mut();
                close_sources(st_ptr, saved, &mut opened[..nopened]);
                run_res?;
            } else if from_summary && nscopes == 0 {
                if spec.gset_flags != 0 {
                    gsets::emit_grand_total(st_ptr, spec, ptr::null_mut())?;
                } else if SpecView::from_ptr(spec_p).is_some_and(|v| v.is_scalar()) {
                    emit_row(st_ptr, 0, 0, &*scube_none())?;
                }
                from_summary = !st.inexact;
            }
            Ok(())
        })();
        if res.is_err() {
            from_summary = false;
        }
        finish_run(
            st_ptr,
            from_summary,
            fallback,
            open_cx,
            period_cx,
            old_cx.cast(),
        );
        res
    }
}

pub unsafe extern "C" fn sift_rs_scope_run(
    st_ptr: *mut PgCustomScanState,
    estate: *mut PgExecutorState,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::status_of(err, unsafe { scope_run_impl(st_ptr, estate) })
}
