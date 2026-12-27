//! Complete Rust migration of `src/col/f2/agg/scope/run.c` & `pg_run.c`:
//! owns the full `Sift Scope Summary` execution lifecycle in Rust, calling only
//! thin flat PG-API leaf primitives in `src/host_pg/f2_agg_pg_scope*.c`.

pub mod abi;
pub mod core;
pub mod cube;
pub mod dim_fetch;
pub mod exec;
pub mod execution;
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

use ::core::ffi::c_void;
use ::core::mem::size_of;
use ::core::ptr;

use sift_abi::{HostMemCtx, HostRel, PgCustomScanState, PgExecutorState, SiftErrBuf, SiftStatus};
use sift_f2_agg::scope::exec::GRAIN_MONTH;
use sift_f2_agg::scope::exec_ext::{ScopeSpanC, union_window_spans};
use sift_f2_agg::two_scope::ScopeMonthWindowC;

use crate::f2::scope::common::Datum;
use crate::f2::scope::exec::lookup_prep::{
    sift_f2_scope_lookup_free, sift_rs_scope_lookup_prepare,
};
use crate::f2::scope::exec::merge::{
    sift_rs_scope_merge_begin, sift_rs_scope_merge_emit_counted, sift_scope_merge_dset1_meas,
    sift_scope_merge_free,
};
use crate::shared::CScopeSpec;
use crate::shared::SiftScopeCubeAccC;

use crate::scope::exec::run::core::apply_period_shift;
use crate::scope::exec::run::core::month_window;
use crate::scope::exec::run::core::scope_key_datum;
use crate::scope::exec::run::core::scope_key_list;
use crate::scope::exec::run::core::switch_cx;
use crate::scope::exec::run::core::verify_member_cover;
use crate::scope::exec::run::exec::add_row;
use crate::scope::exec::run::exec::emit_row;
use crate::scope::exec::run::exec::list_cube_run;
use crate::scope::exec::run::exec::read_summary;
use crate::scope::exec::run::pg::css_meta;
use crate::scope::exec::run::pg::f2s_pg_rel_op;
use crate::scope::exec::run::pg::f2s_pg_state_op;
use crate::scope::exec::run::pg::list_len;
use crate::scope::exec::run::pg::list_nth;
use crate::scope::exec::run::pg::pg_mcxt_create;
use crate::scope::exec::run::pg::pg_mcxt_delete;
use crate::scope::exec::run::pg::pg_mcxt_reset;
use crate::scope::exec::run::pg::rel_close;
use crate::scope::exec::run::pg::rel_info;
use crate::scope::exec::run::pg::rel_open;
use crate::scope::exec::run::pg::scope_close;
use crate::scope::exec::run::pg::scope_open_summary;
use crate::scope::exec::run::pg::scope_view;
use crate::scope::exec::run::pg::scube_free;
use crate::scope::exec::run::pg::scube_none;
use crate::scope::exec::run::pg::state_tail;
use crate::scope::exec::run::pg::tz_is_utc;
use abi::{spec_has_agg_kind, spec_is_scalar};
use dim_fetch::{collect_active_fks, dim_ext_needed, dim_prepare_common};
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
    err: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let st = state_tail(st_ptr);
        let spec_p = list_nth(st.scopes.cast(), idx).cast::<CScopeSpec>();
        let spec = &*spec_p;
        st.spec = spec_p;
        if idx > 0 {
            st.rel = rel_open(spec.relid, spec.is_table, false, err)?;
            if saved.km.is_null() {
                st.km = ptr::null_mut();
            } else {
                let mut new_km = ptr::null_mut();
                crate::check_status(f2s_pg_rel_op(
                    6,
                    spec.summary_oid,
                    false,
                    false,
                    st.rel,
                    ptr::null_mut(),
                    spec.ord,
                    0,
                    0,
                    &mut new_km,
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    err,
                ))?;
                st.km = new_km;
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

        let mut ctx: sift_pg_base::abi::engine::CErrCtx = ::core::mem::zeroed();
        let rid = rel_info(st.rel).1;
        crate::host::sift_errctx_push(&mut ctx, rid);

        let res = (|| -> Result<bool, SiftStatus> {
            let mut es_ptr = estate.cast::<c_void>();
            let mut rr_dml = 0i64;
            crate::check_status(f2s_pg_rel_op(
                8,
                0,
                false,
                false,
                ptr::null_mut(),
                ptr::null_mut(),
                0,
                0,
                0,
                &mut es_ptr,
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
                &mut rr_dml,
                err,
            ))?;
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
                st.key,
                st.key_type,
                spec.key_array,
                rel_ps,
                st.km,
                cm.ec,
                spec.nkey_rel_groups,
                err,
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
            let keys_ptr = if os.keys.is_empty() {
                let mut z = 0i64;
                let _ = &mut z;
                os.keys.as_ptr()
            } else {
                os.keys.as_ptr()
            };
            let sc = scope_open_summary(
                st.rel,
                spec_p.cast(),
                st.km,
                cm.snap,
                span,
                keys_ptr,
                os.keys.len() as u32,
                err,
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
                    st.km,
                    cm.snap,
                    st.member_cover,
                    st.member_cover_type,
                    &os.keys,
                    &mut st.fallback,
                    err,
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
    err: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let st = state_tail(st_ptr);
        let sc = os.sc;
        let saved_keys = st.keys_read;
        let mut ctx: sift_pg_base::abi::engine::CErrCtx = ::core::mem::zeroed();
        let rid = rel_info(os.rel).1;
        crate::host::sift_errctx_push(&mut ctx, rid);

        let res = (|| -> Result<bool, SiftStatus> {
            st.spec = os.spec;
            st.rel = os.rel;
            st.km = os.km;
            st.kr_vals = if os.kr_vals.is_empty() {
                ptr::null_mut()
            } else {
                os.kr_vals.as_mut_ptr()
            };
            st.kr_nulls = if os.kr_nulls.is_empty() {
                ptr::null_mut()
            } else {
                os.kr_nulls.as_mut_ptr()
            };
            st.keys_read = 0;

            ptr::write_bytes(&raw mut st.dim_ext, 0, 1);

            st.dim_ext.w_cur = st.w_cur;
            st.dim_ext.lookup = st.lookup;
            let sp = &*st.spec;
            let mut overflow = false;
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
                    err,
                )?;
                if rc == 0 {
                    st.fallback = c"dimension values cannot be resolved".as_ptr();
                    st.keys_read = saved_keys;
                    return Ok(false);
                }
                overflow = rc < 0;
            }
            st.sc = sc;
            st.member_key_datum = if st.emit_key && sp.by_member && !os.keys.is_empty() {
                scope_key_datum(sp.key_type, st.km, os.keys[0], err)?
            } else {
                0
            };
            let mode = crate::f2::scope::store::delta::serve::sift_f2_scope_mode(sc);
            if mode > st.mode {
                st.mode = mode;
            }
            let sv = scope_view(sc);
            let keys_bound = sp.key_given || sp.key_rel;
            st.nkeys = if keys_bound || sp.topk {
                os.keys.len() as i64
            } else {
                i64::from((*sv.meta).hdr.nkeys)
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
                let r1 = read_summary(st_ptr, sc, w, &os.keys, err);
                st.buf_cubes = false;
                let mut ok_ovf = r1?;
                if ok_ovf {
                    let pending = crate::guard::opt_slice(st.pcubes, st.npending.max(0) as usize);
                    ok_ovf = collect_active_fks(sp, pending, &mut st.dim_ext, err)?
                        && dim_prepare_common(
                            st_ptr,
                            sp,
                            sc,
                            &mut st.dx,
                            Some(&mut st.dim_ext),
                            true,
                            st.query_cx.cast(),
                            &mut st.derived,
                            err,
                        )? == 1;
                }
                let np = st.npending.max(0) as usize;
                let mut emit_err = SiftStatus::Ok;
                for i in 0..np {
                    let pc = &*st.pcubes.add(i);
                    if emit_err == SiftStatus::Ok && ok_ovf && !st.inexact {
                        let (pk, pm) = (*st.pkey.add(i), *st.pmonth.add(i));
                        if let Err(s) = add_row(st_ptr, pc, pk, pm, err) {
                            emit_err = s;
                        }
                    }
                    scube_free(st.pcubes.add(i));
                }
                if emit_err != SiftStatus::Ok {
                    return Err(emit_err);
                }
                ok_ovf && !st.inexact
            } else if sp.list_cube {
                list_cube_run(st_ptr, sc, w, &os.keys, err)?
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
                    err,
                )?
            } else {
                read_summary(st_ptr, sc, w, &os.keys, err)?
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
    spec: *const c_void,
    opened: &mut [OpenSource],
    w: &ScopeMonthWindowC,
    err: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    let st = unsafe { state_tail(st_ptr) };
    let saved = SavedSource {
        spec: st.spec,
        rel: st.rel,
        km: st.km,
    };
    let mut merge = ptr::null_mut();
    if opened.len() != 1 {
        crate::check_status(unsafe { sift_rs_scope_merge_begin(spec, &mut merge, err) })?;
    }
    st.merge = merge;
    st.w_cur = w;
    let mut ok = true;
    for os in opened.iter_mut() {
        match unsafe { read_one_source(st_ptr, w, os, err) } {
            Ok(true) => {}
            Ok(false) => {
                ok = false;
                break;
            }
            Err(status) => {
                st.spec = saved.spec;
                st.rel = saved.rel;
                st.km = saved.km;
                st.sc = ptr::null_mut();
                st.merge = ptr::null_mut();
                st.w_cur = ptr::null();
                unsafe { sift_scope_merge_free(merge.cast()) };
                return Err(status);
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
        let d1m = unsafe { sift_scope_merge_dset1_meas(merge.cast()) };
        st.dset1_meas = d1m;
        let status = unsafe {
            sift_rs_scope_merge_emit_counted(
                merge.cast(),
                ptr::null(),
                st_ptr,
                ptr::null_mut(),
                err,
            )
        };
        if status != SiftStatus::Ok {
            Err(status)
        } else {
            if d1m != -2 && !st.inexact && st.nrows == 0 && unsafe { spec_is_scalar(st.spec) } {
                unsafe { emit_row(st_ptr, 0, 0, &*scube_none(), err)? };
            }
            Ok(!st.inexact)
        }
    } else {
        if !merge.is_null() {
            unsafe { sift_scope_merge_free(merge.cast()) };
        }
        Ok(ok && !st.inexact)
    };
    st.merge = ptr::null_mut();
    st.w_cur = ptr::null();
    st.dset1_meas = -1;
    res
}

unsafe fn close_sources(
    st_ptr: *mut PgCustomScanState,
    saved: SavedSource,
    opened: &mut [OpenSource],
) {
    let st = unsafe { state_tail(st_ptr) };
    let mut eb = SiftErrBuf::uninit_header();
    for os in opened.iter_mut() {
        if !os.sc.is_null() {
            if st.from_summary {
                let sv = unsafe { scope_view(os.sc) };
                if !sv.summary.is_null() {
                    let _ = unsafe {
                        f2s_pg_rel_op(
                            7,
                            0,
                            false,
                            false,
                            sv.summary.cast(),
                            ptr::null_mut(),
                            0,
                            0,
                            0,
                            ptr::null_mut(),
                            ptr::null_mut(),
                            ptr::null_mut(),
                            ptr::null_mut(),
                            ptr::null_mut(),
                            eb.as_mut_ptr(),
                        )
                    };
                }
            }
            unsafe { scope_close(os.sc) };
            os.sc = ptr::null_mut();
        }
        st.keys_read = st.keys_read.wrapping_add(os.keys_read);
        if !os.rel.is_null() && os.rel != saved.rel {
            unsafe { rel_close(os.rel, true, false) };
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
        let has_dist = unsafe { spec_has_agg_kind(st.spec, true) };
        let has_minmax = unsafe { spec_has_agg_kind(st.spec, false) };
        let mut reason = ptr::null();
        let mut eb = SiftErrBuf::uninit_header();
        let _ = unsafe {
            f2s_pg_state_op(
                st_ptr,
                2,
                ptr::null_mut(),
                ptr::null_mut(),
                0,
                has_dist,
                has_minmax,
                &mut reason,
                ptr::null_mut(),
                eb.as_mut_ptr(),
            )
        };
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

/// Top-level C-ABI entrypoint called by `scope_read` in `src/host_pg/f2_agg_pg_scope.c`.
///
/// # Safety
/// `st_ptr`, `estate`, and `err` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_scope_run(
    st_ptr: *mut PgCustomScanState,
    estate: *mut PgExecutorState,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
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
        let open_cx = match pg_mcxt_create(st.rcx, c"sift agg scope open".as_ptr(), err) {
            Ok(cx) => cx,
            Err(s) => {
                switch_cx(old_cx.cast());
                return s;
            }
        };
        let period_cx = if nperiods > 0 {
            match pg_mcxt_create(st.rcx, c"sift agg scope period".as_ptr(), err) {
                Ok(cx) => cx,
                Err(s) => {
                    switch_cx(old_cx.cast());
                    pg_mcxt_delete(open_cx);

                    return s;
                }
            }
        } else {
            st.rcx
        };
        let status = f2s_pg_state_op(
            st_ptr,
            3,
            ptr::null_mut(),
            ptr::null_mut(),
            0,
            false,
            false,
            ptr::null_mut(),
            ptr::null_mut(),
            err,
        );
        if status != SiftStatus::Ok {
            finish_run(
                st_ptr,
                false,
                ptr::null(),
                open_cx,
                period_cx,
                old_cx.cast(),
            );
            return status;
        }
        if st.row_cx.is_null() {
            match pg_mcxt_create(st.rcx, c"sift agg scope row".as_ptr(), err) {
                Ok(cx) => st.row_cx = cx,
                Err(s) => {
                    finish_run(
                        st_ptr,
                        false,
                        ptr::null(),
                        open_cx,
                        period_cx,
                        old_cx.cast(),
                    );
                    return s;
                }
            }
        }
        st.started = true;

        let mut from_summary = months_exact;
        let mut fallback: *const ::core::ffi::c_char = if !from_summary {
            c"the months of the summary are those of UTC, not of the session time zone".as_ptr()
        } else {
            ptr::null()
        };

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
            match month_window(cm.ec, spec, lo_p, lo_t, hi_p, hi_t, win, err) {
                Ok(true) => {}
                Ok(false) => {
                    fallback = c"the time window has a NULL or infinite bound, or spans more months than the cubes are worth".as_ptr();
                    from_summary = false;
                }
                Err(s) => {
                    finish_run(st_ptr, false, fallback, open_cx, period_cx, old_cx.cast());
                    return s;
                }
            }
        }

        let mut ret_status = SiftStatus::Ok;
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
            for (idx, os) in opened.iter_mut().enumerate() {
                nopened = idx + 1;
                match open_nth_source(st_ptr, estate, saved, idx as i32, span, os, err) {
                    Ok(true) => {}
                    Ok(false) => {
                        from_summary = false;
                        break;
                    }
                    Err(s) => {
                        ret_status = s;
                        from_summary = false;
                        break;
                    }
                }
            }
            st.spec = saved.spec;
            st.rel = saved.rel;
            st.km = saved.km;
            st.sc = ptr::null_mut();

            if ret_status == SiftStatus::Ok && from_summary && spec.nlookups > 0 {
                let mut lk_ok = false;
                let status = sift_rs_scope_lookup_prepare(
                    st_ptr,
                    spec_p.cast(),
                    &mut st.lookup,
                    &mut lk_ok,
                    err,
                );
                if status != SiftStatus::Ok {
                    ret_status = status;
                    from_summary = false;
                } else if !lk_ok {
                    fallback = c"dimension values cannot be resolved".as_ptr();
                    from_summary = false;
                }
            }

            if ret_status == SiftStatus::Ok && from_summary {
                switch_cx(period_cx);
                for (p, win) in wins.iter().enumerate() {
                    if !from_summary {
                        break;
                    }
                    st.period = p as i32;
                    apply_period_shift(st.scopes, st.spec, p as i32);
                    match read_open_sources(st_ptr, spec_p.cast(), &mut opened[..nopened], win, err)
                    {
                        Ok(ok) => from_summary = ok,
                        Err(s) => {
                            ret_status = s;
                            from_summary = false;
                            break;
                        }
                    }
                    if nperiods > 0 {
                        pg_mcxt_reset(period_cx);
                    }
                }
            }

            st.from_summary = from_summary;

            sift_f2_scope_lookup_free(&mut st.lookup);
            st.dim_ext.lookup = ptr::null_mut();
            close_sources(st_ptr, saved, &mut opened[..nopened]);
        } else if from_summary && nscopes == 0 {
            if spec_is_scalar(spec_p) {
                if let Err(s) = emit_row(st_ptr, 0, 0, &*scube_none(), err) {
                    ret_status = s;
                    from_summary = false;
                }
            }
            if ret_status == SiftStatus::Ok {
                from_summary = !st.inexact;
            }
        }

        finish_run(
            st_ptr,
            from_summary,
            fallback,
            open_cx,
            period_cx,
            old_cx.cast(),
        );
        ret_status
    }
}
