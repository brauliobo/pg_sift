pub use crate::f2::consts::{SIFT_GONE_NONE, SIFT_GONE_ROWS};
use crate::scope::store::caches::CSiftScopeSpan;
use crate::scope::store::dv_rt::gone_begin;
use crate::scope::store::host_pfree;
use crate::scope::store::hot_cache::CSiftScopeNeedMask;
use crate::scope::store::over::core::{
    CSiftF2sSink, sift_f2b_hook_scube_free, sift_rs_f2b_rowset_sink, span_empty, span_month, span_union,
};
use crate::scope::store::pg::pg_try_copy;
use crate::scope::store::structs::{CScopeParts, ScopeHandle};
use crate::scope::store::unnamed::{sift_scope_xs, xs_on};
use core::ffi::c_void;
use core::ptr;
use sift_f2_cube::shape::{scope_month_end, scope_month_first, scope_month_of};
use sift_f2_scope_store::delta_plan::dv_match_prefix_granule;
pub const SIFT_GONE_MANY: i32 = 2;
use crate::f2::consts::SIFT_TIER_FETCH_BATCH;
pub use crate::f2::scope::common::SIFT_GONE_ABORT;
struct GoneGran {
    slot_idx: i32,
    g: u32,
    rows: Vec<u16>,
}
pub(crate) use crate::scope::store::query_rt::sift_f2b_hook_scube_row_count;
use crate::scope::store::query_rt::{
    sift_f2b_hook_dv_apply_granule, sift_f2b_hook_dv_entry_rows, sift_f2b_hook_dv_gran_id, sift_f2b_hook_dv_info,
    sift_f2b_hook_gone_cacheable, sift_f2b_hook_gone_excl_keys, sift_f2b_hook_gone_materialize_begin,
    sift_f2b_hook_gone_materialize_end, sift_f2b_hook_gone_materialize_gran, sift_f2b_hook_gone_meta_key_months,
    sift_f2b_hook_gone_slot_granules, sift_f2b_hook_parts_slot_ptr,
    sift_pg_over_dv_delta_sink as sift_f2b_hook_dv_delta_sink, sift_pg_over_granule_gone as sift_f2b_hook_granule_gone,
    sift_pg_over_overlay_cap, sift_pg_over_prime_slots as sift_f2b_hook_gone_prime_batch,
};
/* ---- 1. over_dv_delta.c ---- */
pub unsafe fn sift_rs_f2b_dv_entry_rows(e: *const c_void, out: *mut c_void) {
    unsafe { sift_f2b_hook_dv_entry_rows(e.cast(), out.cast()) };
}
pub unsafe fn sift_rs_f2b_decode_dv_granules(
    p: &crate::scope::store::structs::CScopeParts,
    s: *mut c_void,
    dv: *const c_void,
    need: CSiftScopeNeedMask,
    prefix: *const c_void,
    total: u32,
    out: *mut c_void,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let (mut ndirty, mut prefix_nsel, mut prefix_sel) = (0i32, 0u32, ptr::null());
        sift_f2b_hook_dv_info(dv.cast(), prefix.cast(), &mut ndirty, &mut prefix_nsel, &mut prefix_sel);
        let prefix_slice = if prefix_sel.is_null() || prefix_nsel == 0 {
            &[][..]
        } else {
            sift_pg_base::guard::opt_slice(prefix_sel, prefix_nsel as usize)
        };
        let cap = (total as usize).min(8192);
        let mut missing: Vec<u16> = Vec::with_capacity(cap);
        let mut matches: Vec<i32> = Vec::with_capacity(cap);
        let (mut p_sel, mut p_dec) = (0usize, 0u32);
        for d in 0..ndirty {
            let g = sift_f2b_hook_dv_gran_id(dv.cast(), d);
            let mut rows_ptr = ptr::null();
            let ng = {
                let mut __ho_val = 0u32;
                let output = &mut __ho_val;
                (sift_f2b_hook_granule_gone(p, s, g, &mut rows_ptr, output)).map(|()| __ho_val)
            }?;
            let row_slice = if rows_ptr.is_null() || ng == 0 {
                &[][..]
            } else {
                sift_pg_base::guard::opt_slice(rows_ptr, ng as usize)
            };
            dv_match_prefix_granule(g, row_slice, prefix_slice, &mut p_sel, &mut p_dec, &mut matches, &mut missing);
            if !missing.is_empty() && xs_on() {
                (*sift_scope_xs.as_ptr()).dv_rows_decoded += missing.len() as u64;
            }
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
                out.cast(),
            )?;
        }
        Ok(())
    }
}
/* ---- 2. over_dv.c ---- */
#[inline]
fn span_covers(outer: CSiftScopeSpan, inner: CSiftScopeSpan) -> bool {
    outer.all
        || span_empty(inner)
        || (!inner.all && outer.lo <= inner.lo && (outer.hi_open || (!inner.hi_open && inner.hi <= outer.hi)))
}
fn gone_open(p: &crate::scope::store::structs::CScopeParts) -> Result<(), sift_host::SiftError> {
    unsafe {
        let mask = gone_begin(p)?;
        let (nparts, max_rows) = (p.n.get(), pg_try_copy(|| sift_pg_over_overlay_cap(p))?);
        let mut grans: Vec<GoneGran> = Vec::new();
        let mut total = 0u32;
        let mut ok = true;
        for i in 0..nparts {
            if !ok {
                break;
            }
            if i % SIFT_TIER_FETCH_BATCH as i32 == 0 {
                let end = nparts.min(i + SIFT_TIER_FETCH_BATCH as i32);
                sift_f2b_hook_gone_prime_batch(p, i, end, (&raw const mask).cast())?;
            }
            let mut g_arr = ptr::null_mut();
            let mut ng = 0u32;
            sift_f2b_hook_gone_slot_granules(p, i, &mask, &mut g_arr, &mut ng)?;
            if ng == 0 {
                continue;
            }
            let slot_ptr = sift_f2b_hook_parts_slot_ptr(p, i);
            for k in 0..(ng as usize) {
                let g = *g_arr.add(k);
                let mut rows_ptr = ptr::null();
                let mut n = 0u32;
                let r_str = sift_f2b_hook_granule_gone(p, slot_ptr, g, &mut rows_ptr, &mut n);
                if let Err(e) = r_str {
                    host_pfree(g_arr as *mut u8);
                    return Err(e);
                }
                if n == 0 {
                    continue;
                }
                if u64::from(total) + u64::from(n) > max_rows {
                    ok = false;
                    break;
                }
                let rows = sift_pg_base::guard::opt_slice(rows_ptr, n as usize).to_vec();
                total += n;
                grans.push(GoneGran { slot_idx: i, g, rows });
            }
            host_pfree(g_arr as *mut u8);
        }
        let mut rowset = ptr::null_mut();
        let mut page = ptr::null_mut();
        let mut old_cx = None;
        if ok && !grans.is_empty() {
            sift_f2b_hook_gone_materialize_begin(p, total, &mut rowset, &mut page, &mut old_cx)?;
            for gr in &grans {
                let r_x = sift_f2b_hook_gone_materialize_gran(
                    p,
                    rowset,
                    page.cast(),
                    gr.slot_idx,
                    gr.g,
                    gr.rows.as_ptr(),
                    gr.rows.len() as u32,
                );
                if let Err(e) = r_x {
                    let _ = sift_f2b_hook_gone_materialize_end(p, ptr::null_mut(), page.cast(), old_cx, false, 0);
                    return Err(e);
                }
            }
        }
        sift_f2b_hook_gone_materialize_end(p, rowset, page.cast(), old_cx, ok, grans.len() as u32)
    }
}
fn gone_cover(p: &CScopeParts, span: CSiftScopeSpan) -> Result<(), sift_host::SiftError> {
    if p.gone_read.get() && span_covers(p.gone_loaded.get(), span) {
        return Ok(());
    }
    p.gone_span.set(span_union(p.gone_span.get(), span));
    gone_open(p)
}
fn cache_has_key_span(
    p: &crate::scope::store::structs::CScopeParts,
    key: i64,
    span: CSiftScopeSpan,
) -> Result<bool, sift_host::SiftError> {
    unsafe {
        if span.all {
            let all = CSiftScopeSpan { lo: 0, hi: 0, all: true, hi_open: false, pad: [0; 6] };
            return Ok(crate::scope::store::over::probe_cache::sift_f2s_gone_cache_has(p, key, all));
        }
        let lo_m = scope_month_of(span.lo);
        let hi_m = scope_month_of(if span.hi_open { i64::MAX } else { span.hi - 1 });
        let (lo_first, hi_end) = (scope_month_first(lo_m), scope_month_end(hi_m));
        if span.lo == lo_first
            && (span.hi_open || (span.hi < i64::MAX && span.hi == hi_end))
            && (i64::from(hi_m) - i64::from(lo_m)) < 64
        {
            for m in lo_m..=hi_m {
                if !crate::scope::store::over::probe_cache::sift_f2s_gone_cache_has(p, key, span_month(m)) {
                    return Ok(false);
                }
            }
            return Ok(true);
        }
        let (mut has_meta, mut key_found, mut nmonths, mut months) = (false, false, 0u32, ptr::null_mut::<i32>());
        sift_f2b_hook_gone_meta_key_months(p, key, &mut has_meta, &mut key_found, &mut nmonths, &mut months)?;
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
                if !crate::scope::store::over::probe_cache::sift_f2s_gone_cache_has(p, key, span_month(mid)) {
                    ok = false;
                    break;
                }
            }
        }
        host_pfree(months as *mut u8);
        Ok(ok)
    }
}
fn cache_covers_exclusions(
    p: &crate::scope::store::structs::CScopeParts,
    span: CSiftScopeSpan,
) -> Result<bool, sift_host::SiftError> {
    unsafe {
        if !sift_f2b_hook_gone_cacheable(p) {
            return Ok(false);
        }
        if span_empty(span) {
            return Ok(true);
        }
        let (mut nkeys, mut keys) = (0u32, ptr::null_mut());
        let ok_list = {
            let mut __ho_val = false;
            let output = &mut __ho_val;
            (sift_f2b_hook_gone_excl_keys(p, &mut nkeys, &mut keys, output)).map(|()| __ho_val)
        }?;
        if !ok_list {
            host_pfree(keys as *mut u8);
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
                    host_pfree(keys as *mut u8);
                    return Err(e);
                }
            }
        }
        host_pfree(keys as *mut u8);
        Ok(all_ok)
    }
}
pub(crate) use crate::scope::store::query_rt::sift_f2b_hook_slot_dirty_run as sift_rs_f2b_slot_dirty;
/// Reads the rows deleted in `span`; false when they are too many.
pub(crate) fn prepare_gone(p: &CScopeParts, span: CSiftScopeSpan) -> Result<bool, sift_host::SiftError> {
    if !p.any_dirty {
        return Ok(true);
    }
    gone_cover(p, span)?;
    Ok(!p.gone_many.get())
}
impl ScopeHandle {
    /// Reads the rows deleted in `span` that the exclusions of the summary need; false when they are too many.
    pub fn prepare_exclusions(&self, span: CSiftScopeSpan) -> Result<bool, sift_host::SiftError> {
        let p = self.parts();
        p.gone_span.set(span);
        if !p.any_dirty {
            p.gone_loaded.set(CSiftScopeSpan { all: true, ..CSiftScopeSpan::default() });
            p.gone_read.set(true);
            return Ok(true);
        }
        if !p.need_summary_excl || cache_covers_exclusions(p, span)? {
            return Ok(true);
        }
        prepare_gone(p, span)
    }
}
pub unsafe fn sift_rs_f2b_gone_sink(
    p: &crate::scope::store::structs::CScopeParts,
    scope_key: i64,
    span: CSiftScopeSpan,
    sink: &mut CSiftF2sSink,
) -> Result<i32, sift_host::SiftError> {
    unsafe {
        if !p.gone_read.get() {
            let dv_ok = {
                let mut __ho_val = false;
                let output = &mut __ho_val;
                (sift_f2b_hook_dv_delta_sink(p, scope_key, span, sink, output)).map(|()| __ho_val)
            }?;
            if dv_ok {
                return Ok(SIFT_GONE_ROWS);
            }
        }
        sink.reset()?;
        gone_cover(p, span)?;
        if p.gone_many.get() {
            return Ok(SIFT_GONE_ABORT as i32);
        }
        let gone = p.gone.get();
        if !gone.is_null() {
            sift_rs_f2b_rowset_sink(p, gone.cast(), scope_key, span, sink)?;
        }
        Ok(SIFT_GONE_ROWS)
    }
}
fn gone_one(
    p: &crate::scope::store::structs::CScopeParts,
    scope_key: i64,
    span: CSiftScopeSpan,
    many: i32,
    out: *mut c_void,
) -> Result<i32, sift_host::SiftError> {
    unsafe {
        let cacheable = sift_f2b_hook_gone_cacheable(p);
        if cacheable {
            let mut what = 0i32;
            let hit =
                crate::scope::store::over::probe_cache::sift_rs_f2b_gone_cache_get(p, scope_key, span, out, &mut what)?;
            if hit {
                return Ok(what);
            }
        }
        let mut sink = CSiftF2sSink::single(out, p.sc)?;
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
            let put_ptr = if what == SIFT_GONE_ROWS { out as *const u8 } else { ptr::null() };
            crate::scope::store::over::probe_cache::sift_rs_f2b_gone_cache_put(p, scope_key, span, put_ptr.cast())?;
        }
        Ok(what)
    }
}
pub fn sift_rs_f2b_gone_span_cube(
    p: &crate::scope::store::structs::CScopeParts,
    scope_key: i64,
    span: CSiftScopeSpan,
    out: *mut c_void,
    what_out: &mut i32,
) -> Result<(), sift_host::SiftError> {
    let what = if p.any_dirty { gone_one(p, scope_key, span, SIFT_GONE_ABORT as i32, out)? } else { SIFT_GONE_NONE };
    *what_out = what;
    Ok(())
}
pub fn sift_rs_f2b_gone_cube(
    arg: &crate::scope::store::structs::CScopeParts,
    scope_key: i64,
    month: i32,
    out: *mut c_void,
) -> Result<i32, sift_host::SiftError> {
    let what = gone_one(arg, scope_key, span_month(month), SIFT_GONE_MANY, out)?;
    Ok(what)
}
