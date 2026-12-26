//! Live Rust FFI implementations replacing:
//! - `src/col/f2/scope/over_dv_delta.c`
//! - `src/col/f2/scope/over_dv.c`

use core::ffi::c_void;
use core::mem::MaybeUninit;
use core::ptr;
use core::slice;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_cube::shape::{scope_month_end, scope_month_first, scope_month_of};
use sift_f2_scope_store::delta_plan::dv_match_prefix_granule;

use super::caches::CSiftScopeSpan;
use super::host_pfree;
use super::hot_cache::CSiftScopeNeedMask;
use super::misc_utils::{sift_scope_xs, xs_on};
use super::over_core::{
    CSiftF2sSink, sift_f2b_hook_scube_free, sift_rs_f2b_rowset_sink, sift_rs_f2b_sink_one,
    sift_rs_f2b_sink_reset, span_empty, span_month, span_union,
};
use crate::ffi_guard;

pub const SIFT_GONE_NONE: i32 = 0;
pub const SIFT_GONE_ROWS: i32 = 1;
pub const SIFT_GONE_MANY: i32 = 2;
pub use crate::f2::scope::common::SIFT_GONE_ABORT;

const SIFT_TIER_FETCH_BATCH: i32 = 8;

struct GoneGran {
    slot_idx: i32,
    g: u32,
    rows: Vec<u16>,
}

use super::query_rt::sift_f2b_hook_dv_apply_granule;
use super::query_rt::sift_f2b_hook_dv_entry_rows;
use super::query_rt::sift_f2b_hook_dv_gran_id;
use super::query_rt::sift_f2b_hook_dv_info;
use super::query_rt::sift_f2b_hook_gone_begin;
use super::query_rt::sift_f2b_hook_gone_cacheable;
use super::query_rt::sift_f2b_hook_gone_excl_keys;
use super::query_rt::sift_f2b_hook_gone_mark_clean;
use super::query_rt::sift_f2b_hook_gone_materialize_begin;
use super::query_rt::sift_f2b_hook_gone_materialize_end;
use super::query_rt::sift_f2b_hook_gone_materialize_gran;
use super::query_rt::sift_f2b_hook_gone_meta_key_months;
use super::query_rt::sift_f2b_hook_gone_rowset;
use super::query_rt::sift_f2b_hook_gone_set_span;
use super::query_rt::sift_f2b_hook_gone_slot_granules;
use super::query_rt::sift_f2b_hook_gone_state;
use super::query_rt::sift_f2b_hook_parts_cfg;
use super::query_rt::sift_f2b_hook_parts_slot_ptr;
pub(crate) use super::query_rt::sift_f2b_hook_sc_parts;
pub(crate) use super::query_rt::sift_f2b_hook_scube_row_count;
use super::query_rt::sift_f2b_hook_slot_dirty_run;
use super::query_rt::sift_pg_over_dv_delta_sink as sift_f2b_hook_dv_delta_sink;
use super::query_rt::sift_pg_over_granule_gone as sift_f2b_hook_granule_gone;
use super::query_rt::sift_pg_over_prime_slots as sift_f2b_hook_gone_prime_batch;

/* ---- 1. over_dv_delta.c ---- */

/// Replaces `sift_f2s_dv_entry_rows` (`src/col/f2/scope/over_dv_delta.c`).
///
/// # Safety
/// `e` and `out` must be valid pointers.
pub unsafe extern "C" fn sift_rs_f2b_dv_entry_rows(e: *const c_void, out: *mut c_void) {
    // SAFETY: copies slice pointers from `SiftDvDeltaEntry` to `SiftScopeRows`.
    unsafe { sift_f2b_hook_dv_entry_rows(e, out) };
}

/// Replaces `sift_f2s_decode_dv_granules` (`src/col/f2/scope/over_dv_delta.c`).
///
/// # Safety
/// All pointers must be valid.
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_f2b_decode_dv_granules(
    p: *mut c_void,
    s: *mut c_void,
    dv: *const c_void,
    need: CSiftScopeNeedMask,
    prefix: *const c_void,
    total: u32,
    out: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let mut ndirty = 0i32;
        let mut prefix_nsel = 0u32;
        let mut prefix_sel: *const u64 = ptr::null();
        // SAFETY: reads DV dirty count and prefix selected array.
        unsafe {
            sift_f2b_hook_dv_info(dv, prefix, &mut ndirty, &mut prefix_nsel, &mut prefix_sel)
        };
        let prefix_slice = if prefix_sel.is_null() || prefix_nsel == 0 {
            &[][..]
        } else {
            // SAFETY: `prefix_sel` spans `prefix_nsel` sorted keys.
            unsafe { slice::from_raw_parts(prefix_sel, prefix_nsel as usize) }
        };
        let cap = (total as usize).min(8192);
        let mut missing: Vec<u16> = Vec::with_capacity(cap);
        let mut matches: Vec<i32> = Vec::with_capacity(cap);
        let mut p_sel = 0usize;
        let mut p_dec = 0u32;
        for d in 0..ndirty {
            // SAFETY: `d < ndirty`.
            let g = unsafe { sift_f2b_hook_dv_gran_id(dv, d) };
            let mut rows_ptr: *const u16 = ptr::null();
            let mut ng = 0u32;
            crate::guard::host_try(|eb| {
                // SAFETY: fetches gone row ordinals for granule `g`.
                unsafe { sift_f2b_hook_granule_gone(p, s, g, &mut rows_ptr, &mut ng, eb) }
            })?;
            let row_slice = if rows_ptr.is_null() || ng == 0 {
                &[][..]
            } else {
                // SAFETY: `rows_ptr` spans `ng` row ordinals.
                unsafe { slice::from_raw_parts(rows_ptr, ng as usize) }
            };
            dv_match_prefix_granule(
                g,
                row_slice,
                prefix_slice,
                &mut p_sel,
                &mut p_dec,
                &mut matches,
                &mut missing,
            );
            if !missing.is_empty() && xs_on() {
                // SAFETY: stats increment.
                unsafe { (*sift_scope_xs.as_ptr()).dv_rows_decoded += missing.len() as u64 };
            }
            crate::guard::host_try(|eb| {
                // SAFETY: decodes missing rows and appends into `out`.
                unsafe {
                    sift_f2b_hook_dv_apply_granule(
                        p,
                        s,
                        g,
                        need,
                        prefix,
                        rows_ptr,
                        ng,
                        matches.as_ptr(),
                        missing.as_ptr(),
                        missing.len() as u32,
                        out,
                        eb,
                    )
                }
            })?;
        }
        Ok(())
    })
}

/* ---- 2. over_dv.c ---- */

#[inline]
fn span_covers(outer: CSiftScopeSpan, inner: CSiftScopeSpan) -> bool {
    outer.all
        || span_empty(inner)
        || (!inner.all
            && outer.lo <= inner.lo
            && (outer.hi_open || (!inner.hi_open && inner.hi <= outer.hi)))
}

fn gone_open(p: *mut c_void) -> Result<(), sift_host::SiftError> {
    let mut nparts = 0i32;
    let mut max_rows = 0u64;
    let mut mask: *const c_void = ptr::null();
    crate::guard::host_try(|eb| {
        // SAFETY: resets `gone_cx` and obtains read mask + row cap.
        unsafe { sift_f2b_hook_gone_begin(p, &mut nparts, &mut max_rows, &mut mask, eb) }
    })?;
    let mut grans: Vec<GoneGran> = Vec::new();
    let mut total = 0u32;
    let mut ok = true;
    for i in 0..nparts {
        if !ok {
            break;
        }
        if i % SIFT_TIER_FETCH_BATCH == 0 {
            let end = nparts.min(i + SIFT_TIER_FETCH_BATCH);
            crate::guard::host_try(|eb| {
                // SAFETY: primes batch of slots.
                unsafe { sift_f2b_hook_gone_prime_batch(p, i, end, mask, eb) }
            })?;
        }
        let mut g_arr: *mut u32 = ptr::null_mut();
        let mut ng = 0u32;
        crate::guard::host_try(|eb| {
            // SAFETY: collects candidate dirty granules for slot `i`.
            unsafe { sift_f2b_hook_gone_slot_granules(p, i, mask, &mut g_arr, &mut ng, eb) }
        })?;
        if ng == 0 {
            continue;
        }
        // SAFETY: gets `&p->s[i]`.
        let slot_ptr = unsafe { sift_f2b_hook_parts_slot_ptr(p, i) };
        for k in 0..(ng as usize) {
            // SAFETY: `k < ng`.
            let g = unsafe { *g_arr.add(k) };
            let mut rows_ptr: *const u16 = ptr::null();
            let mut n = 0u32;
            let r_str = crate::guard::host_try(|eb| {
                // SAFETY: reads gone rows in granule `g`.
                unsafe { sift_f2b_hook_granule_gone(p, slot_ptr, g, &mut rows_ptr, &mut n, eb) }
            });
            if let Err(e) = r_str {
                // SAFETY: frees `g_arr`.
                unsafe { host_pfree(g_arr as *mut c_void) };
                return Err(e);
            }
            if n == 0 {
                continue;
            }
            if u64::from(total) + u64::from(n) > max_rows {
                ok = false;
                break;
            }
            // SAFETY: copies `n` row ordinals.
            let rows = unsafe { core::slice::from_raw_parts(rows_ptr, n as usize) }.to_vec();
            total += n;
            grans.push(GoneGran {
                slot_idx: i,
                g,
                rows,
            });
        }
        // SAFETY: frees `g_arr`.
        unsafe { host_pfree(g_arr as *mut c_void) };
    }
    let mut rowset: *mut c_void = ptr::null_mut();
    let mut page: *mut c_void = ptr::null_mut();
    let mut old_cx: *mut c_void = ptr::null_mut();
    if ok && !grans.is_empty() {
        crate::guard::host_try(|eb| {
            // SAFETY: switches into `gone_cx` and allocates rowset + read page.
            unsafe {
                sift_f2b_hook_gone_materialize_begin(
                    p,
                    total,
                    &mut rowset,
                    &mut page,
                    &mut old_cx,
                    eb,
                )
            }
        })?;
        for gr in &grans {
            let r_x = crate::guard::host_try(|eb| {
                // SAFETY: decodes rows of granule and appends into `rowset`.
                unsafe {
                    sift_f2b_hook_gone_materialize_gran(
                        p,
                        rowset,
                        page,
                        gr.slot_idx,
                        gr.g,
                        gr.rows.as_ptr(),
                        gr.rows.len() as u32,
                        eb,
                    )
                }
            });
            if let Err(e) = r_x {
                let mut eb = SiftErrBuf::uninit_header();
                // SAFETY: restores memory context on failure.
                let _ = unsafe {
                    sift_f2b_hook_gone_materialize_end(
                        p,
                        ptr::null_mut(),
                        page,
                        old_cx,
                        false,
                        0,
                        eb.as_mut_ptr(),
                    )
                };
                return Err(e);
            }
        }
    }
    crate::guard::host_try(|eb| {
        // SAFETY: finishes rowset, restores context, sets `gone_loaded`/`gone_read` and xs stats.
        unsafe {
            sift_f2b_hook_gone_materialize_end(p, rowset, page, old_cx, ok, grans.len() as u32, eb)
        }
    })
}

#[derive(Copy, Clone, Default)]
struct GoneState {
    any_dirty: bool,
    gone_read: bool,
    gone_many: bool,
    has_gone: bool,
    need_summary_excl: bool,
    gone_loaded: CSiftScopeSpan,
    gone_span: CSiftScopeSpan,
}

fn read_gone_state(p: *const c_void) -> GoneState {
    let mut s = GoneState::default();
    // SAFETY: reads `p` gone state fields without throwing.
    unsafe {
        sift_f2b_hook_gone_state(
            p,
            &mut s.any_dirty,
            &mut s.gone_read,
            &mut s.gone_many,
            &mut s.has_gone,
            &mut s.need_summary_excl,
            &mut s.gone_loaded,
            &mut s.gone_span,
        );
    }
    s
}

fn gone_cover(p: *mut c_void, span: CSiftScopeSpan) -> Result<(), sift_host::SiftError> {
    let gs = read_gone_state(p);
    if gs.gone_read && span_covers(gs.gone_loaded, span) {
        return Ok(());
    }
    // SAFETY: updates `p->gone_span`.
    unsafe { sift_f2b_hook_gone_set_span(p, span_union(gs.gone_span, span)) };
    gone_open(p)
}

fn cache_has_key_span(
    p: *const c_void,
    key: i64,
    span: CSiftScopeSpan,
) -> Result<bool, sift_host::SiftError> {
    if span.all {
        let all = CSiftScopeSpan {
            lo: 0,
            hi: 0,
            all: true,
            hi_open: false,
            pad: [0; 6],
        };
        // SAFETY: queries gone cache directly in Rust.
        return Ok(unsafe { super::over_probe_cache::sift_f2s_gone_cache_has(p, key, all) });
    }
    let lo_m = scope_month_of(span.lo);
    let hi_m = scope_month_of(if span.hi_open { i64::MAX } else { span.hi - 1 });
    let (lo_first, hi_end) = (scope_month_first(lo_m), scope_month_end(hi_m));
    if span.lo == lo_first
        && (span.hi_open || (span.hi < i64::MAX && span.hi == hi_end))
        && (i64::from(hi_m) - i64::from(lo_m)) < 64
    {
        for m in lo_m..=hi_m {
            // SAFETY: queries gone cache directly in Rust for month `m`.
            if !unsafe { super::over_probe_cache::sift_f2s_gone_cache_has(p, key, span_month(m)) } {
                return Ok(false);
            }
        }
        return Ok(true);
    }
    let (mut has_meta, mut key_found, mut nmonths, mut months) =
        (false, false, 0u32, ptr::null_mut::<i32>());
    super::call_eb(|eb| {
        // SAFETY: reads monthmap month_ids for `key`.
        unsafe {
            sift_f2b_hook_gone_meta_key_months(
                p,
                key,
                &mut has_meta,
                &mut key_found,
                &mut nmonths,
                &mut months,
                eb,
            )
        }
    })?;
    if !has_meta {
        return Ok(false);
    }
    if !key_found {
        return Ok(true);
    }
    if nmonths == 0 {
        return Ok(false);
    }
    let mut ok = true;
    for i in 0..(nmonths as usize) {
        // SAFETY: `i < nmonths`.
        let mid = unsafe { *months.add(i) };
        if mid >= lo_m && mid <= hi_m {
            // SAFETY: queries gone cache directly in Rust for `mid`.
            if !unsafe { super::over_probe_cache::sift_f2s_gone_cache_has(p, key, span_month(mid)) }
            {
                ok = false;
                break;
            }
        }
    }
    // SAFETY: frees `months`.
    unsafe { host_pfree(months as *mut c_void) };
    Ok(ok)
}

fn cache_covers_exclusions(
    p: *const c_void,
    span: CSiftScopeSpan,
) -> Result<bool, sift_host::SiftError> {
    // SAFETY: checks cacheability.
    if !unsafe { sift_f2b_hook_gone_cacheable(p) } {
        return Ok(false);
    }
    if span_empty(span) {
        return Ok(true);
    }
    let mut nkeys = 0u32;
    let mut keys: *mut i64 = ptr::null_mut();
    let mut ok_list = false;
    crate::guard::host_try(|eb| {
        // SAFETY: collects target keys.
        unsafe { sift_f2b_hook_gone_excl_keys(p, &mut nkeys, &mut keys, &mut ok_list, eb) }
    })?;
    if !ok_list {
        // SAFETY: frees `keys`.
        unsafe { host_pfree(keys as *mut c_void) };
        return Ok(false);
    }
    let mut all_ok = true;
    for i in 0..(nkeys as usize) {
        // SAFETY: `i < nkeys`.
        let k = unsafe { *keys.add(i) };
        match cache_has_key_span(p, k, span) {
            Ok(true) => {}
            Ok(false) => {
                all_ok = false;
                break;
            }
            Err(e) => {
                // SAFETY: frees `keys`.
                unsafe { host_pfree(keys as *mut c_void) };
                return Err(e);
            }
        }
    }
    // SAFETY: frees `keys`.
    unsafe { host_pfree(keys as *mut c_void) };
    Ok(all_ok)
}

/// Replaces `sift_f2s_slot_dirty` (`src/col/f2/scope/over_dv.c`).
///
/// # Safety
/// `p`, `s`, `dirty_out`, and `err` must be valid pointers.
pub unsafe extern "C" fn sift_rs_f2b_slot_dirty(
    p: *mut c_void,
    s: *mut c_void,
    dirty_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        crate::guard::host_try(|eb| {
            // SAFETY: checks slot dirty/exclusion status.
            unsafe { sift_f2b_hook_slot_dirty_run(p, s, dirty_out, eb) }
        })
    })
}

/// Replaces `sift_f2s_prepare_gone` (`src/col/f2/scope/over_dv.c`).
///
/// # Safety
/// `p`, `ok_out`, and `err` must be valid pointers.
pub unsafe extern "C" fn sift_rs_f2b_prepare_gone(
    p: *mut c_void,
    span: CSiftScopeSpan,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let gs = read_gone_state(p);
        if !gs.any_dirty {
            // SAFETY: writes output.
            unsafe { *ok_out = true };
            return Ok(());
        }
        gone_cover(p, span)?;
        let after = read_gone_state(p);
        // SAFETY: writes output.
        unsafe { *ok_out = !after.gone_many };
        Ok(())
    })
}

/// Replaces `sift_f2_scope_prepare_exclusions` (`src/col/f2/scope/over_dv.c`).
///
/// # Safety
/// `sc`, `ok_out`, and `err` must be valid pointers.
pub unsafe extern "C" fn sift_rs_f2b_prepare_exclusions(
    sc: *mut c_void,
    span: CSiftScopeSpan,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: extracts `sc->entity.arg`.
        let p = unsafe { sift_f2b_hook_sc_parts(sc) };
        // SAFETY: updates `p->gone_span`.
        unsafe { sift_f2b_hook_gone_set_span(p, span) };
        let gs = read_gone_state(p);
        if !gs.any_dirty {
            // SAFETY: marks clean.
            unsafe {
                sift_f2b_hook_gone_mark_clean(p);
                *ok_out = true;
            }
            return Ok(());
        }
        if !gs.need_summary_excl || cache_covers_exclusions(p, span)? {
            // SAFETY: writes output.
            unsafe { *ok_out = true };
            return Ok(());
        }
        gone_cover(p, span)?;
        let after = read_gone_state(p);
        // SAFETY: writes output.
        unsafe { *ok_out = !after.gone_many };
        Ok(())
    })
}

/// Replaces `sift_f2s_gone_sink` (`src/col/f2/scope/over_dv.c`).
///
/// # Safety
/// `p`, `k`, `what_out`, and `err` must be valid pointers.
pub unsafe extern "C" fn sift_rs_f2b_gone_sink(
    p: *mut c_void,
    scope_key: i64,
    span: CSiftScopeSpan,
    k: *mut CSiftF2sSink,
    what_out: *mut i32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let gs = read_gone_state(p);
        let gone_read = gs.gone_read;
        if !gone_read {
            let mut dv_ok = false;
            crate::guard::host_try(|eb| {
                // SAFETY: attempts fast DV delta sink path.
                unsafe { sift_f2b_hook_dv_delta_sink(p, scope_key, span, k, &mut dv_ok, eb) }
            })?;
            if dv_ok {
                // SAFETY: writes result.
                unsafe { *what_out = SIFT_GONE_ROWS };
                return Ok(());
            }
        }
        crate::guard::host_try(|eb| {
            // SAFETY: resets sink before fallback.
            unsafe { sift_rs_f2b_sink_reset(k, eb) }
        })?;
        gone_cover(p, span)?;
        if read_gone_state(p).gone_many {
            // SAFETY: writes abort status.
            unsafe { *what_out = SIFT_GONE_ABORT };
            return Ok(());
        }
        // SAFETY: reads `p->gone`.
        let gone = unsafe { sift_f2b_hook_gone_rowset(p) };
        if !gone.is_null() {
            crate::guard::host_try(|eb| {
                // SAFETY: feeds gone rows into `k`.
                unsafe { sift_rs_f2b_rowset_sink(p, gone, scope_key, span, k, eb) }
            })?;
        }
        // SAFETY: writes rows status.
        unsafe { *what_out = SIFT_GONE_ROWS };
        Ok(())
    })
}

fn gone_one(
    p: *mut c_void,
    scope_key: i64,
    span: CSiftScopeSpan,
    many: i32,
    out: *mut c_void,
) -> Result<i32, sift_host::SiftError> {
    // SAFETY: checks cacheability.
    let cacheable = unsafe { sift_f2b_hook_gone_cacheable(p) };
    if cacheable {
        let mut what = 0i32;
        let mut hit = false;
        crate::guard::host_try(|eb| {
            // SAFETY: looks up cached gone cube directly in Rust.
            unsafe {
                super::over_probe_cache::sift_rs_f2b_gone_cache_get(
                    p, scope_key, span, out, &mut what, &mut hit, eb,
                )
            }
        })?;
        if hit {
            return Ok(what);
        }
    }
    let mut k = MaybeUninit::<CSiftF2sSink>::zeroed();
    // SAFETY: gets `p->sc`.
    let sc_cfg = unsafe { sift_f2b_hook_parts_cfg(p) };
    crate::guard::host_try(|eb| {
        // SAFETY: initializes single-cube sink.
        unsafe { sift_rs_f2b_sink_one(out, sc_cfg, k.as_mut_ptr(), eb) }
    })?;
    // SAFETY: initialized.
    let mut k = unsafe { k.assume_init() };
    let mut gwhat = 0i32;
    crate::guard::host_try(|eb| {
        // SAFETY: populates sink with gone rows.
        unsafe { sift_rs_f2b_gone_sink(p, scope_key, span, &mut k, &mut gwhat, eb) }
    })?;
    if gwhat == SIFT_GONE_ABORT {
        // SAFETY: frees cube on abort.
        unsafe { sift_f2b_hook_scube_free(out) };
        return Ok(many);
    }
    // SAFETY: reads `out->row_count`.
    let what = if unsafe { sift_f2b_hook_scube_row_count(out) } > 0 {
        SIFT_GONE_ROWS
    } else {
        // SAFETY: frees empty cube.
        unsafe { sift_f2b_hook_scube_free(out) };
        SIFT_GONE_NONE
    };
    if cacheable {
        let put_ptr = if what == SIFT_GONE_ROWS {
            out as *const c_void
        } else {
            ptr::null()
        };
        crate::guard::host_try(|eb| {
            // SAFETY: stores gone cube in cache directly in Rust.
            unsafe {
                super::over_probe_cache::sift_rs_f2b_gone_cache_put(p, scope_key, span, put_ptr, eb)
            }
        })?;
    }
    Ok(what)
}

/// Replaces `sift_f2s_gone_span_cube` (`src/col/f2/scope/over_dv.c`).
///
/// # Safety
/// `p`, `out`, `what_out`, and `err` must be valid pointers.
pub unsafe extern "C" fn sift_rs_f2b_gone_span_cube(
    p: *mut c_void,
    scope_key: i64,
    span: CSiftScopeSpan,
    out: *mut c_void,
    what_out: *mut i32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let what = if read_gone_state(p).any_dirty {
            gone_one(p, scope_key, span, SIFT_GONE_ABORT, out)?
        } else {
            SIFT_GONE_NONE
        };
        // SAFETY: writes output.
        unsafe { *what_out = what };
        Ok(())
    })
}

/// Replaces `sift_f2s_gone_cube` (`src/col/f2/scope/over_dv.c`).
///
/// # Safety
/// `arg`, `out`, `what_out`, and `err` must be valid pointers.
pub unsafe extern "C" fn sift_rs_f2b_gone_cube(
    arg: *mut c_void,
    scope_key: i64,
    month: i32,
    out: *mut c_void,
    what_out: *mut i32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let what = gone_one(arg, scope_key, span_month(month), SIFT_GONE_MANY, out)?;
        // SAFETY: writes output.
        unsafe { *what_out = what };
        Ok(())
    })
}
