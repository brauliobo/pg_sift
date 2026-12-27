//! Live Rust FFI implementations replacing:
//! - `src/col/f2/scope/over_dv_delta.c`
//! - `src/col/f2/scope/over_dv.c`

use core::ffi::c_void;
use core::{ptr, slice};
use sift_pg_base::host_result;

use sift_abi::SiftErrBuf;
use sift_f2_cube::shape::{scope_month_end, scope_month_first, scope_month_of};
use sift_f2_scope_store::delta_plan::dv_match_prefix_granule;

use crate::scope::store::caches::CSiftScopeSpan;
use crate::scope::store::host_pfree;
use crate::scope::store::hot_cache::CSiftScopeNeedMask;
use crate::scope::store::over::core::CSiftF2sSink;
use crate::scope::store::over::core::sift_f2b_hook_scube_free;
use crate::scope::store::over::core::sift_rs_f2b_rowset_sink;
use crate::scope::store::over::core::span_empty;
use crate::scope::store::over::core::span_month;
use crate::scope::store::over::core::span_union;
use crate::scope::store::unnamed::sift_scope_xs;
use crate::scope::store::unnamed::xs_on;

pub use crate::f2::consts::SIFT_GONE_NONE;

pub use crate::f2::consts::SIFT_GONE_ROWS;
pub const SIFT_GONE_MANY: i32 = 2;
pub use crate::f2::scope::common::SIFT_GONE_ABORT;

use crate::f2::consts::SIFT_TIER_FETCH_BATCH;

struct GoneGran {
    slot_idx: i32,
    g: u32,
    rows: Vec<u16>,
}

use crate::scope::store::query_rt::sift_f2b_hook_dv_apply_granule;
use crate::scope::store::query_rt::sift_f2b_hook_dv_entry_rows;
use crate::scope::store::query_rt::sift_f2b_hook_dv_gran_id;
use crate::scope::store::query_rt::sift_f2b_hook_dv_info;
use crate::scope::store::query_rt::sift_f2b_hook_gone_begin;
use crate::scope::store::query_rt::sift_f2b_hook_gone_cacheable;
use crate::scope::store::query_rt::sift_f2b_hook_gone_excl_keys;
use crate::scope::store::query_rt::sift_f2b_hook_gone_mark_clean;
use crate::scope::store::query_rt::sift_f2b_hook_gone_materialize_begin;
use crate::scope::store::query_rt::sift_f2b_hook_gone_materialize_end;
use crate::scope::store::query_rt::sift_f2b_hook_gone_materialize_gran;
use crate::scope::store::query_rt::sift_f2b_hook_gone_meta_key_months;
use crate::scope::store::query_rt::sift_f2b_hook_gone_rowset;
use crate::scope::store::query_rt::sift_f2b_hook_gone_set_span;
use crate::scope::store::query_rt::sift_f2b_hook_gone_slot_granules;
use crate::scope::store::query_rt::sift_f2b_hook_gone_state;
use crate::scope::store::query_rt::sift_f2b_hook_parts_slot_ptr;
pub(crate) use crate::scope::store::query_rt::sift_f2b_hook_sc_parts;
pub(crate) use crate::scope::store::query_rt::sift_f2b_hook_scube_row_count;
use crate::scope::store::query_rt::sift_pg_over_dv_delta_sink as sift_f2b_hook_dv_delta_sink;
use crate::scope::store::query_rt::sift_pg_over_granule_gone as sift_f2b_hook_granule_gone;
use crate::scope::store::query_rt::sift_pg_over_prime_slots as sift_f2b_hook_gone_prime_batch;

/* ---- 1. over_dv_delta.c ---- */

/// Replaces `sift_f2s_dv_entry_rows` (`src/col/f2/scope/over_dv_delta.c`).
///
/// # Safety
/// `e` and `out` must be valid pointers.
pub unsafe fn sift_rs_f2b_dv_entry_rows(e: *const c_void, out: *mut c_void) {
    // SAFETY: copies slice pointers from `SiftDvDeltaEntry` to `SiftScopeRows`.
    unsafe { sift_f2b_hook_dv_entry_rows(e.cast(), out.cast()) };
}

/// Replaces `sift_f2s_decode_dv_granules` (`src/col/f2/scope/over_dv_delta.c`).
///
/// # Safety
/// All pointers must be valid.
#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_rs_f2b_decode_dv_granules(
    p: *mut crate::scope::store::structs::CScopeParts,
    s: *mut c_void,
    dv: *const c_void,
    need: CSiftScopeNeedMask,
    prefix: *const c_void,
    total: u32,
    out: *mut c_void,
) -> Result<(), sift_host::SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let mut ndirty = 0i32;
        let mut prefix_nsel = 0u32;
        let mut prefix_sel = ptr::null();

        sift_f2b_hook_dv_info(
            dv.cast(),
            prefix.cast(),
            &mut ndirty,
            &mut prefix_nsel,
            &mut prefix_sel,
        );
        let prefix_slice = if prefix_sel.is_null() || prefix_nsel == 0 {
            &[][..]
        } else {
            slice::from_raw_parts(prefix_sel, prefix_nsel as usize)
        };
        let cap = (total as usize).min(8192);
        let mut missing: Vec<u16> = Vec::with_capacity(cap);
        let mut matches: Vec<i32> = Vec::with_capacity(cap);
        let mut p_sel = 0usize;
        let mut p_dec = 0u32;
        for d in 0..ndirty {
            let g = sift_f2b_hook_dv_gran_id(dv.cast(), d);
            let mut rows_ptr = ptr::null();
            let ng = sift_pg_base::guard::host_out(0u32, |output, eb| {
                sift_f2b_hook_granule_gone(p, s, g, &mut rows_ptr, output, eb)
            })?;
            let row_slice = if rows_ptr.is_null() || ng == 0 {
                &[][..]
            } else {
                slice::from_raw_parts(rows_ptr, ng as usize)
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
                (*sift_scope_xs.as_ptr()).dv_rows_decoded += missing.len() as u64;
            }

            host_result!(sift_f2b_hook_dv_apply_granule(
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
                out.cast()
            ))?;
        }
        Ok(())
    }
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

fn gone_open(
    p: *mut crate::scope::store::structs::CScopeParts,
) -> Result<(), sift_host::SiftError> {
    // SAFETY: pointer, alignment, and lifetime invariants are upheld by the surrounding bounds checks.
    unsafe {
        let (nparts, max_rows, mask) = sift_pg_base::guard::host_out(
            (0i32, 0u64, ptr::null()),
            |(nparts, max_rows, mask), eb| sift_f2b_hook_gone_begin(p, nparts, max_rows, mask, eb),
        )?;
        let mut grans: Vec<GoneGran> = Vec::new();
        let mut total = 0u32;
        let mut ok = true;
        for i in 0..nparts {
            if !ok {
                break;
            }
            if i % SIFT_TIER_FETCH_BATCH as i32 == 0 {
                let end = nparts.min(i + SIFT_TIER_FETCH_BATCH as i32);
                host_result!(sift_f2b_hook_gone_prime_batch(p, i, end, mask))?;
            }
            let mut g_arr = ptr::null_mut();
            let ng = sift_pg_base::guard::host_out(0u32, |output, eb| {
                sift_f2b_hook_gone_slot_granules(p, i, mask.cast(), &mut g_arr, output, eb)
            })?;
            if ng == 0 {
                continue;
            }
            let slot_ptr = sift_f2b_hook_parts_slot_ptr(p, i);
            for k in 0..(ng as usize) {
                let g = *g_arr.add(k);
                let mut rows_ptr = ptr::null();
                let mut n = 0u32;
                let r_str = sift_pg_base::host_result!(sift_f2b_hook_granule_gone(
                    p,
                    slot_ptr,
                    g,
                    &mut rows_ptr,
                    &mut n
                ));
                if let Err(e) = r_str {
                    host_pfree(g_arr as *mut c_void);
                    return Err(e);
                }
                if n == 0 {
                    continue;
                }
                if u64::from(total) + u64::from(n) > max_rows {
                    ok = false;
                    break;
                }
                let rows = core::slice::from_raw_parts(rows_ptr, n as usize).to_vec();
                total += n;
                grans.push(GoneGran {
                    slot_idx: i,
                    g,
                    rows,
                });
            }
            host_pfree(g_arr as *mut c_void);
        }
        let mut rowset = ptr::null_mut();
        let mut page = ptr::null_mut();
        let mut old_cx = ptr::null_mut();
        if ok && !grans.is_empty() {
            host_result!(sift_f2b_hook_gone_materialize_begin(
                p,
                total,
                &mut rowset,
                &mut page,
                &mut old_cx
            ))?;
            for gr in &grans {
                let r_x = sift_pg_base::host_result!(sift_f2b_hook_gone_materialize_gran(
                    p,
                    rowset,
                    page,
                    gr.slot_idx,
                    gr.g,
                    gr.rows.as_ptr(),
                    gr.rows.len() as u32
                ));
                if let Err(e) = r_x {
                    let mut eb = SiftErrBuf::uninit_header();
                    let _ = sift_f2b_hook_gone_materialize_end(
                        p,
                        ptr::null_mut(),
                        page,
                        old_cx,
                        false,
                        0,
                        eb.as_mut_ptr(),
                    );
                    return Err(e);
                }
            }
        }

        sift_pg_base::host_result!(sift_f2b_hook_gone_materialize_end(
            p,
            rowset,
            page,
            old_cx,
            ok,
            grans.len() as u32
        ))
    }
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

fn read_gone_state(p: *const crate::scope::store::structs::CScopeParts) -> GoneState {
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

fn gone_cover(
    p: *mut crate::scope::store::structs::CScopeParts,
    span: CSiftScopeSpan,
) -> Result<(), sift_host::SiftError> {
    let gs = read_gone_state(p);
    if gs.gone_read && span_covers(gs.gone_loaded, span) {
        return Ok(());
    }
    // SAFETY: updates `p->gone_span`.
    unsafe { sift_f2b_hook_gone_set_span(p, span_union(gs.gone_span, span)) };
    gone_open(p)
}

fn cache_has_key_span(
    p: *const crate::scope::store::structs::CScopeParts,
    key: i64,
    span: CSiftScopeSpan,
) -> Result<bool, sift_host::SiftError> {
    // SAFETY: pointer, alignment, and lifetime invariants are upheld by the surrounding bounds checks.
    unsafe {
        if span.all {
            let all = CSiftScopeSpan {
                lo: 0,
                hi: 0,
                all: true,
                hi_open: false,
                pad: [0; 6],
            };
            return Ok(
                crate::scope::store::over::probe_cache::sift_f2s_gone_cache_has(p, key, all),
            );
        }
        let lo_m = scope_month_of(span.lo);
        let hi_m = scope_month_of(if span.hi_open { i64::MAX } else { span.hi - 1 });
        let (lo_first, hi_end) = (scope_month_first(lo_m), scope_month_end(hi_m));
        if span.lo == lo_first
            && (span.hi_open || (span.hi < i64::MAX && span.hi == hi_end))
            && (i64::from(hi_m) - i64::from(lo_m)) < 64
        {
            for m in lo_m..=hi_m {
                if !crate::scope::store::over::probe_cache::sift_f2s_gone_cache_has(
                    p,
                    key,
                    span_month(m),
                ) {
                    return Ok(false);
                }
            }
            return Ok(true);
        }
        let (mut has_meta, mut key_found, mut nmonths, mut months) =
            (false, false, 0u32, ptr::null_mut::<i32>());
        crate::scope::store::call_eb(|eb| {
            sift_f2b_hook_gone_meta_key_months(
                p,
                key,
                &mut has_meta,
                &mut key_found,
                &mut nmonths,
                &mut months,
                eb,
            )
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
        for &mid in sift_pg_base::guard::opt_slice(months, nmonths as usize) {
            if mid >= lo_m && mid <= hi_m {
                if !crate::scope::store::over::probe_cache::sift_f2s_gone_cache_has(
                    p,
                    key,
                    span_month(mid),
                ) {
                    ok = false;
                    break;
                }
            }
        }
        host_pfree(months as *mut c_void);
        Ok(ok)
    }
}

fn cache_covers_exclusions(
    p: *const crate::scope::store::structs::CScopeParts,
    span: CSiftScopeSpan,
) -> Result<bool, sift_host::SiftError> {
    // SAFETY: pointer, alignment, and lifetime invariants are upheld by the surrounding bounds checks.
    unsafe {
        if !sift_f2b_hook_gone_cacheable(p) {
            return Ok(false);
        }
        if span_empty(span) {
            return Ok(true);
        }
        let mut nkeys = 0u32;
        let mut keys = ptr::null_mut();
        let ok_list = sift_pg_base::guard::host_out(false, |output, eb| {
            sift_f2b_hook_gone_excl_keys(p, &mut nkeys, &mut keys, output, eb)
        })?;
        if !ok_list {
            host_pfree(keys as *mut c_void);
            return Ok(false);
        }
        let mut all_ok = true;
        for i in 0..(nkeys as usize) {
            let k = *keys.add(i);
            match cache_has_key_span(p, k, span) {
                Ok(true) => {}
                Ok(false) => {
                    all_ok = false;
                    break;
                }
                Err(e) => {
                    host_pfree(keys as *mut c_void);
                    return Err(e);
                }
            }
        }
        host_pfree(keys as *mut c_void);
        Ok(all_ok)
    }
}

pub(crate) use crate::scope::store::query_rt::sift_f2b_hook_slot_dirty_run as sift_rs_f2b_slot_dirty;

/// Replaces `sift_f2s_prepare_gone` (`src/col/f2/scope/over_dv.c`).
///
/// # Safety
/// `p`, `ok_out`, and `err` must be valid pointers.
pub unsafe fn sift_rs_f2b_prepare_gone(
    p: *mut crate::scope::store::structs::CScopeParts,
    span: CSiftScopeSpan,
    ok_out: *mut bool,
) -> Result<(), sift_host::SiftError> {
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
}

/// Replaces `sift_f2_scope_prepare_exclusions` (`src/col/f2/scope/over_dv.c`).
///
/// # Safety
/// `sc`, `ok_out`, and `err` must be valid pointers.
pub unsafe fn sift_rs_f2b_prepare_exclusions(
    sc: *mut sift_abi::HostScope,
    span: CSiftScopeSpan,
    ok_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let p = sift_f2b_hook_sc_parts(sc.cast());
        sift_f2b_hook_gone_set_span(p, span);
        let gs = read_gone_state(p);
        if !gs.any_dirty {
            sift_f2b_hook_gone_mark_clean(p);
            *ok_out = true;

            return Ok(());
        }
        if !gs.need_summary_excl || cache_covers_exclusions(p, span)? {
            *ok_out = true;
            return Ok(());
        }
        gone_cover(p, span)?;
        let after = read_gone_state(p);
        *ok_out = !after.gone_many;
        Ok(())
    }
}

pub(crate) unsafe fn sift_rs_f2b_gone_sink(
    p: *mut crate::scope::store::structs::CScopeParts,
    scope_key: i64,
    span: CSiftScopeSpan,
    sink: &mut CSiftF2sSink,
) -> Result<i32, sift_host::SiftError> {
    if !read_gone_state(p).gone_read {
        let dv_ok = sift_pg_base::guard::host_out(false, |output, eb| unsafe {
            sift_f2b_hook_dv_delta_sink(p, scope_key, span, sink, output, eb)
        })?;
        if dv_ok {
            return Ok(SIFT_GONE_ROWS);
        }
    }
    unsafe { sink.reset() }?;
    gone_cover(p, span)?;
    if read_gone_state(p).gone_many {
        return Ok(SIFT_GONE_ABORT as i32);
    }
    let gone = unsafe { sift_f2b_hook_gone_rowset(p) };
    if !gone.is_null() {
        unsafe { sift_rs_f2b_rowset_sink(p, gone, scope_key, span, sink) }?;
    }
    Ok(SIFT_GONE_ROWS)
}

fn gone_one(
    p: *mut crate::scope::store::structs::CScopeParts,
    scope_key: i64,
    span: CSiftScopeSpan,
    many: i32,
    out: *mut c_void,
) -> Result<i32, sift_host::SiftError> {
    // SAFETY: pointer, alignment, and lifetime invariants are upheld by the surrounding bounds checks.
    unsafe {
        let cacheable = sift_f2b_hook_gone_cacheable(p);
        if cacheable {
            let mut what = 0i32;
            let mut hit = false;

            crate::scope::store::over::probe_cache::sift_rs_f2b_gone_cache_get(
                p, scope_key, span, out, &mut what, &mut hit,
            )?;
            if hit {
                return Ok(what);
            }
        }
        let mut sink = CSiftF2sSink::single(out, (*p).sc)?;
        let gwhat = sift_rs_f2b_gone_sink(p, scope_key, span, &mut sink)?;
        if gwhat == SIFT_GONE_ABORT as i32 {
            sift_f2b_hook_scube_free(out);
            return Ok(many);
        }
        let what = if sift_f2b_hook_scube_row_count(out.cast()) > 0 {
            SIFT_GONE_ROWS
        } else {
            sift_f2b_hook_scube_free(out);
            SIFT_GONE_NONE
        };
        if cacheable {
            let put_ptr = if what == SIFT_GONE_ROWS {
                out as *const c_void
            } else {
                ptr::null()
            };

            crate::scope::store::over::probe_cache::sift_rs_f2b_gone_cache_put(
                p, scope_key, span, put_ptr,
            )?;
        }
        Ok(what)
    }
}

/// Replaces `sift_f2s_gone_span_cube` (`src/col/f2/scope/over_dv.c`).
///
/// # Safety
/// `p`, `out`, `what_out` must be valid pointers.
pub unsafe fn sift_rs_f2b_gone_span_cube(
    p: *mut crate::scope::store::structs::CScopeParts,
    scope_key: i64,
    span: CSiftScopeSpan,
    out: *mut c_void,
    what_out: &mut i32,
) -> Result<(), sift_host::SiftError> {
    let what = if read_gone_state(p).any_dirty {
        gone_one(p, scope_key, span, SIFT_GONE_ABORT as i32, out)?
    } else {
        SIFT_GONE_NONE
    };
    *what_out = what;
    Ok(())
}

/// Replaces `sift_f2s_gone_cube` (`src/col/f2/scope/over_dv.c`).
///
/// # Safety
/// `arg`, `out`, `what_out` must be valid pointers.
pub unsafe fn sift_rs_f2b_gone_cube(
    arg: *mut crate::scope::store::structs::CScopeParts,
    scope_key: i64,
    month: i32,
    out: *mut c_void,
    what_out: &mut i32,
) -> Result<(), sift_host::SiftError> {
    let what = gone_one(arg, scope_key, span_month(month), SIFT_GONE_MANY, out)?;
    *what_out = what;
    Ok(())
}
