//! Format 1 build-time key column merge, rewrite, and report entrypoints.

use core::ffi::{c_int, c_void};
use core::ptr;

use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::am_table_ffi::f1_setsum::sift_cset_pres_leaf_ok;
use crate::flip1_bm25::SiftSegEntry;
use crate::flip2_f1::pagg_types::{SiftCPaggCensusC, SiftCPaggSpecC};
use crate::r3_f1_bm_ffi::abi::{
    SIFT_COL_FORMAT_PRESENCE, SIFT_COL_MAX_COLS, SIFT_SEG_IMMUTABLE, SIFT_SEG_SCOPE,
    sift_r3_mcxt_create, sift_r3_mcxt_current, sift_r3_mcxt_delete, sift_r3_mcxt_reset,
};
use crate::r3_f1_bm_ffi::keycols::{
    KeycolsRelInfoC, SIFT_COL_AUTO_ADD_PCT, SIFT_COL_AUTO_KEEP_PCT, SIFT_CSET_BLOOM,
    SIFT_CSET_PLIST, SIFT_CSET_PRES, SIFT_CSET_RUNS, append_name, cstr_to_str, get_opt_string,
    key_shaped_impl, set_chosen, sift_catalog_write_ok, sift_col_format_minor,
    sift_r3_kc_close_heap, sift_r3_kc_ktab_spec, sift_r3_kc_leaf_name, sift_r3_kc_open_heap,
    sift_r3_kc_rel_info, sift_r3_kc_try_lock_heap,
};
use crate::r3_f1_bm_ffi::seg::prune::sift_rs_cseg_pre_census;
use crate::r3_f1_bm_ffi::seg::seg_core::{cseg_close_impl, cseg_open_impl, sift_r3_dir_segs};
use crate::r3_f1_bm_ffi::seg::seg_core_ffi::sift_rs_col_dir_read;
use crate::r3_f1_bm_ffi::seg::sets::cseg_set_impl;
use crate::r3_f1_bm_ffi::seg::sets_ffi::sift_rs_cseg_set_kinds;

unsafe fn try_lock_for_report(index: *mut c_void) -> Result<bool, SiftError> {
    if sift_col_format_minor.load(core::sync::atomic::Ordering::Relaxed)
        < i32::from(SIFT_COL_FORMAT_PRESENCE)
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_catalog_write_ok`.
        || !unsafe { sift_catalog_write_ok() }
    {
        return Ok(false);
    }
    let mut locked = false;
    crate::guard::host_try(|eb| {
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_r3_kc_try_lock_heap`.
        unsafe { sift_r3_kc_try_lock_heap(index, &mut locked, eb) }
    })?;
    Ok(locked)
}

/// FFI entrypoint for `sift_col_auto_keys_merge`.
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_col_auto_keys_merge(
    index: *mut c_void,
    in_segs: *const SiftSegEntry,
    n: c_int,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: `index` is valid per caller contract.
        if !unsafe { try_lock_for_report(index)? } {
            // SAFETY: `out` is valid and within bounds per caller contract.
            unsafe { *out = false };
            return Ok(());
        }
        // SAFETY: Zero-initialized representation is valid for this C-ABI struct.
        let mut rel: KeycolsRelInfoC = unsafe { core::mem::zeroed() };
        crate::guard::host_try(|eb| {
            // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_r3_kc_rel_info`.
            unsafe { sift_r3_kc_rel_info(index, &mut rel, eb) }
        })?;
        // SAFETY: `rel.pagg` is valid and properly aligned per caller contract.
        let pagg = unsafe { &*rel.pagg };
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `get_opt_string`.
        if unsafe { get_opt_string(index, 1)? }.is_some() && !pagg.keyauto {
            // SAFETY: `out` is valid and within bounds per caller contract.
            unsafe { *out = false };
            return Ok(());
        }
        // SAFETY: creates temporary merge context.
        let cx = unsafe {
            super::super::scope::floor_sample::create_temp_mcxt(c"sift_col auto keys merge")?
        };
        let mut units = 0u32;
        let mut cubed = [0u32; SIFT_COL_MAX_COLS];
        let minor = sift_col_format_minor.load(core::sync::atomic::Ordering::Relaxed);
        let scan_res = (|| -> Result<(), SiftError> {
            for i in 0..(n as usize) {
                // SAFETY: Caller guarantees valid pointers and ABI preconditions for `cseg_open_impl`.
                let seg = unsafe { cseg_open_impl(index, in_segs.add(i), cx)? };
                // SAFETY: `seg` is valid and non-null per caller contract.
                units += unsafe { (*seg).nsb };
                // SAFETY: Zero-initialized representation is valid for this C-ABI struct.
                let mut census: SiftCPaggCensusC = unsafe { core::mem::zeroed() };
                crate::guard::host_try(|eb| {
                    // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_rs_cseg_pre_census`.
                    unsafe { sift_rs_cseg_pre_census(seg, rel.pagg, minor, 0, &mut census, eb) }
                })?;
                for d in 0..(pagg.ndims as usize) {
                    if !pagg.dim[d].cal {
                        cubed[pagg.dim[d].leaf as usize] += census.dim[d];
                    }
                }
                // SAFETY: Caller guarantees valid pointers and ABI preconditions for `cseg_close_impl`.
                unsafe { cseg_close_impl(seg)? };
                // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_r3_mcxt_reset`.
                crate::guard::host_try(|eb| unsafe { sift_r3_mcxt_reset(cx, eb) })?;
            }
            Ok(())
        })();
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_r3_mcxt_delete`.
        let _ = unsafe { sift_r3_mcxt_delete(cx, ptr::null_mut()) };
        scan_res?;
        let mut heap: *mut c_void = ptr::null_mut();
        let mut pushed = false;
        crate::guard::host_try(|eb| {
            // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_r3_kc_open_heap`.
            unsafe { sift_r3_kc_open_heap(index, false, &mut heap, &mut pushed, eb) }
        })?;
        let mut list = String::new();
        let mut added = false;
        // SAFETY: `rel.schema` is valid and non-null per caller contract.
        let ncols = unsafe { (*rel.schema).ncols as usize };
        let pick_res = (|| -> Result<(), SiftError> {
            for (c, &cubed_c) in cubed.iter().enumerate().take(ncols) {
                // SAFETY: `rel.schema` is valid and non-null per caller contract.
                let d = unsafe { &*(*rel.schema).cols.add(c) };
                if pagg.set[c] {
                    // SAFETY: Caller guarantees valid pointers and ABI preconditions for `cstr_to_str`, `sift_r3_kc_leaf_name`.
                    append_name(&mut list, unsafe {
                        cstr_to_str(sift_r3_kc_leaf_name(index, d.attno))
                    });
                } else if units > 0
                    && u64::from(cubed_c) * 100 < u64::from(units) * SIFT_COL_AUTO_ADD_PCT
                    // SAFETY: Caller guarantees valid pointers and ABI preconditions for `key_shaped_impl`.
                    && unsafe { key_shaped_impl(heap, index, rel.schema, d)? }
                {
                    // SAFETY: Caller guarantees valid pointers and ABI preconditions for `cstr_to_str`, `sift_r3_kc_leaf_name`.
                    append_name(&mut list, unsafe {
                        cstr_to_str(sift_r3_kc_leaf_name(index, d.attno))
                    });
                    added = true;
                }
            }
            Ok(())
        })();
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_r3_kc_close_heap`.
        let _ = unsafe { sift_r3_kc_close_heap(heap, false, ptr::null_mut()) };
        pick_res?;
        if added {
            // SAFETY: Caller guarantees valid pointers and ABI preconditions for `set_chosen`.
            unsafe { set_chosen(index, &list)? };
        }
        // SAFETY: `out` is valid and within bounds per caller contract.
        unsafe { *out = added };
        Ok(())
    })
}

/// FFI entrypoint for `sift_col_pagg_rewrite`.
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_col_pagg_rewrite(
    index: *mut c_void,
    in_segs: *const SiftSegEntry,
    n: c_int,
    spec: *mut SiftCPaggSpecC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: Zero-initialized representation is valid for this C-ABI struct.
        let mut rel: KeycolsRelInfoC = unsafe { core::mem::zeroed() };
        crate::guard::host_try(|eb| {
            // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_r3_kc_rel_info`.
            unsafe { sift_r3_kc_rel_info(index, &mut rel, eb) }
        })?;
        // SAFETY: `spec` is valid and within bounds per caller contract.
        unsafe { *spec = *rel.pagg };
        // SAFETY: `spec` is valid and properly aligned per caller contract.
        let sr = unsafe { &mut *spec };
        if sift_col_format_minor.load(core::sync::atomic::Ordering::Relaxed) < i32::from(SIFT_COL_FORMAT_PRESENCE)
            // SAFETY: Caller guarantees valid pointers and ABI preconditions for `get_opt_string`.
            || (unsafe { get_opt_string(index, 1)? }.is_some() && !sr.keyauto)
        {
            return Ok(());
        }
        // SAFETY: reads keycols option flags from `index`.
        let flags = unsafe { super::kc_opt_flags(index) };
        let (_ko_auto, _kc_auto, dl_auto, _rk_on, _arrlen, _has_scope) = (
            flags.ko_auto,
            flags.kc_auto,
            flags.dl_auto,
            flags.rk_on,
            flags.arrlen,
            flags.has_scope,
        );
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_r3_mcxt_current`.
        let cur = unsafe { sift_r3_mcxt_current() };
        let mut cx: *mut HostMemCtx = ptr::null_mut();
        crate::guard::host_try(|eb| {
            // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_r3_mcxt_create`.
            unsafe {
                sift_r3_mcxt_create(cur, c"sift_col rewrite keys".as_ptr(), false, &mut cx, eb)
            }
        })?;
        // SAFETY: `rel.schema` is valid and non-null per caller contract.
        let ncols = unsafe { (*rel.schema).ncols as usize };
        let mut kept = false;
        let scan_res = (|| -> Result<(), SiftError> {
            for i in 0..(n as usize) {
                // SAFETY: Caller guarantees valid pointers and ABI preconditions for `cseg_open_impl`.
                let seg = unsafe { cseg_open_impl(index, in_segs.add(i), cx)? };
                for l in 0..ncols {
                    // SAFETY: `rel.schema` is valid and non-null per caller contract.
                    let def = unsafe { &*(*rel.schema).cols.add(l) };
                    if !sr.set[l]
                        && !sr.hll[l]
                        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_cset_pres_leaf_ok`.
                        && unsafe { sift_cset_pres_leaf_ok(rel.schema, def) }
                    {
                        let mut kinds = 0u32;
                        crate::guard::host_try(|eb| {
                            // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_rs_cseg_set_kinds`.
                            unsafe { sift_rs_cseg_set_kinds(seg, l as c_int, &mut kinds, eb) }
                        })?;
                        if kinds != 0 {
                            sr.set[l] = true;
                            sr.pres[l] = true;
                            sr.lookup[l] |= dl_auto;
                            kept = true;
                        }
                    }
                }
                // SAFETY: Caller guarantees valid pointers and ABI preconditions for `cseg_close_impl`.
                unsafe { cseg_close_impl(seg)? };
                // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_r3_mcxt_reset`.
                crate::guard::host_try(|eb| unsafe { sift_r3_mcxt_reset(cx, eb) })?;
            }
            Ok(())
        })();
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_r3_mcxt_delete`.
        let _ = unsafe { sift_r3_mcxt_delete(cx, ptr::null_mut()) };
        scan_res?;
        if kept {
            sr.keyauto = true;
            crate::guard::host_try(|eb| {
                // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_r3_kc_ktab_spec`.
                unsafe { sift_r3_kc_ktab_spec(rel.schema, spec, eb) }
            })?;
        }
        Ok(())
    })
}

/// FFI entrypoint for `sift_col_auto_keys_report`.
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_col_auto_keys_report(
    index: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: Zero-initialized representation is valid for this C-ABI struct.
        let mut rel: KeycolsRelInfoC = unsafe { core::mem::zeroed() };
        crate::guard::host_try(|eb| {
            // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_r3_kc_rel_info`.
            unsafe { sift_r3_kc_rel_info(index, &mut rel, eb) }
        })?;
        // SAFETY: `rel.pagg` is valid and properly aligned per caller contract.
        let spec = unsafe { &*rel.pagg };
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_r3_mcxt_current`.
        let cur = unsafe { sift_r3_mcxt_current() };
        let mut cx: *mut HostMemCtx = ptr::null_mut();
        crate::guard::host_try(|eb| {
            // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_r3_mcxt_create`.
            unsafe { sift_r3_mcxt_create(cur, c"sift_col auto keys".as_ptr(), false, &mut cx, eb) }
        })?;
        let mut snap: *mut c_void = ptr::null_mut();
        crate::guard::host_try(|eb| {
            // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_rs_col_dir_read`, `null`.
            unsafe { sift_rs_col_dir_read(index, 0, false, ptr::null(), &mut snap, eb) }
        })?;
        let mut nsegs: c_int = 0;
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_r3_dir_segs`.
        let segs = unsafe { sift_r3_dir_segs(snap, &mut nsegs) };
        let minor = sift_col_format_minor.load(core::sync::atomic::Ordering::Relaxed);
        let mut units = 0u32;
        let mut have = [0u32; SIFT_COL_MAX_COLS];
        let mut cubed = [0u32; SIFT_COL_MAX_COLS];
        let scan_res = (|| -> Result<(), SiftError> {
            for i in 0..(nsegs.max(0) as usize) {
                // SAFETY: `segs.add` is valid and properly aligned per caller contract.
                let e = unsafe { &*segs.add(i) };
                if e.kind != SIFT_SEG_IMMUTABLE || (e.flags & SIFT_SEG_SCOPE) != 0 {
                    continue;
                }
                // SAFETY: Caller guarantees valid pointers and ABI preconditions for `cseg_open_impl`.
                let seg = unsafe { cseg_open_impl(index, e, cx)? };
                // SAFETY: `seg` is valid and non-null per caller contract.
                let nsb = unsafe { (*seg).nsb };
                // SAFETY: `seg` is valid and non-null per caller contract.
                let ncols = unsafe { (*(*seg).schema).ncols as usize };
                units += nsb;
                // SAFETY: Zero-initialized representation is valid for this C-ABI struct.
                let mut census: SiftCPaggCensusC = unsafe { core::mem::zeroed() };
                crate::guard::host_try(|eb| {
                    // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_rs_cseg_pre_census`.
                    unsafe { sift_rs_cseg_pre_census(seg, rel.pagg, minor, 0, &mut census, eb) }
                })?;
                for d in 0..(spec.ndims as usize) {
                    if !spec.dim[d].cal {
                        cubed[spec.dim[d].leaf as usize] += census.dim[d];
                    }
                }
                for (l, hslot) in have.iter_mut().enumerate().take(ncols) {
                    if !spec.pres[l] {
                        continue;
                    }
                    for u in 0..nsb {
                        let mut len = 0u32;
                        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `cseg_set_impl`.
                        let blob = unsafe { cseg_set_impl(seg, l as c_int, u, &mut len)? };
                        if !blob.is_null() && len > 0 {
                            // SAFETY: `blob` is valid and within bounds per caller contract.
                            let k = unsafe { *blob };
                            if matches!(
                                k,
                                SIFT_CSET_PRES | SIFT_CSET_PLIST | SIFT_CSET_RUNS | SIFT_CSET_BLOOM
                            ) {
                                *hslot += 1;
                            }
                        }
                    }
                }
                // SAFETY: Caller guarantees valid pointers and ABI preconditions for `cseg_close_impl`.
                unsafe { cseg_close_impl(seg)? };
                // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_r3_mcxt_reset`.
                crate::guard::host_try(|eb| unsafe { sift_r3_mcxt_reset(cx, eb) })?;
            }
            Ok(())
        })();
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_r3_mcxt_delete`.
        let _ = unsafe { sift_r3_mcxt_delete(cx, ptr::null_mut()) };
        // SAFETY: `snap` is a valid directory snapshot.
        unsafe { crate::r3_aex_ffi::sift_dir_free(snap) };
        scan_res?;
        // SAFETY: `rel.schema` is valid and non-null per caller contract.
        let ncols = unsafe { (*rel.schema).ncols as usize };
        let mut kept = String::new();
        let mut left = String::new();
        for l in 0..ncols {
            if !spec.pres[l] {
                continue;
            }
            // SAFETY: `rel.schema` is valid and non-null per caller contract.
            let d = unsafe { &*(*rel.schema).cols.add(l) };
            // SAFETY: Caller guarantees valid pointers and ABI preconditions for `cstr_to_str`, `sift_r3_kc_leaf_name`.
            let name = unsafe { cstr_to_str(sift_r3_kc_leaf_name(index, d.attno)) };
            if units > 0
                && (u64::from(cubed[l]) * 100 >= u64::from(units) * SIFT_COL_AUTO_KEEP_PCT
                    || u64::from(have[l]) * 100 < u64::from(units) * SIFT_COL_AUTO_KEEP_PCT)
            {
                append_name(&mut left, name);
            } else {
                append_name(&mut kept, name);
            }
        }
        if !left.is_empty() {
            // SAFETY: Caller guarantees valid pointers and ABI preconditions for `set_chosen`.
            unsafe { set_chosen(index, &kept)? };
        }
        Ok(())
    })
}
