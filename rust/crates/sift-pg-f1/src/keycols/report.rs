//! Format 1 build-time key column merge, rewrite, and report entrypoints.

use crate::common::host_out;
use crate::pg::mcxt::host_mcxt_reset;
use core::ffi::c_int;
use core::ptr;

use sift_abi::{HostMemCtx, HostRel};
use sift_host::SiftError;

use crate::abi::bm::{
    SIFT_COL_FORMAT_PRESENCE, SIFT_COL_MAX_COLS, SIFT_SEG_IMMUTABLE, SIFT_SEG_SCOPE,
    sift_r3_mcxt_create, sift_r3_mcxt_current, sift_r3_mcxt_delete,
};
use crate::bm25::SiftSegEntry;
use crate::keycols::{
    SIFT_COL_AUTO_ADD_PCT, SIFT_COL_AUTO_KEEP_PCT, SIFT_CSET_BLOOM, SIFT_CSET_PLIST,
    SIFT_CSET_PRES, SIFT_CSET_RUNS, append_name, cstr_to_str, get_opt_string, key_shaped_impl,
    set_chosen, sift_catalog_write_ok, sift_col_format_minor, sift_r3_kc_close_heap,
    sift_r3_kc_ktab_spec, sift_r3_kc_leaf_name, sift_r3_kc_open_heap, sift_r3_kc_try_lock_heap,
};
use crate::pagg::types::{SiftCPaggCensusC, SiftCPaggSpecC};
use crate::seg::core::cseg_close_impl;
use crate::seg::core::cseg_open_impl;
use crate::seg::core::sift_r3_dir_segs;
use crate::seg::core_exports::sift_rs_col_dir_read;
use crate::seg::prune::sift_rs_cseg_pre_census;
use crate::seg::sets::cseg_set_impl;
use crate::seg::sets_exports::sift_rs_cseg_set_kinds;
use crate::table::col::setsum::sift_cset_pres_leaf_ok;

unsafe fn try_lock_for_report(index: *mut HostRel) -> Result<bool, SiftError> {
    if sift_col_format_minor.load(core::sync::atomic::Ordering::Relaxed)
        < i32::from(SIFT_COL_FORMAT_PRESENCE)
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_catalog_write_ok`.
        || !unsafe { sift_catalog_write_ok() }
    {
        return Ok(false);
    }
    // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_r3_kc_try_lock_heap`.
    let locked = unsafe { sift_r3_kc_try_lock_heap(index) }?;
    Ok(locked)
}

/// # Safety
/// All pointers must be valid.
pub unsafe fn sift_rs_col_auto_keys_merge(
    index: *mut HostRel,
    in_segs: *const SiftSegEntry,
    n: c_int,
    out: &mut bool,
) -> Result<(), SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        {
            if !try_lock_for_report(index)? {
                *out = false;
                return Ok(());
            }
            let rel = crate::leaf::pg::keycols_info(index)?;
            let pagg = &*rel.pagg;
            if get_opt_string(crate::col::am::tramps::sift_col_options_key_columns(index)).is_some()
                && !pagg.keyauto
            {
                *out = false;
                return Ok(());
            }
            let cx = crate::scope::floor_sample::create_temp_mcxt(c"sift_col auto keys merge")?;
            let mut units = 0u32;
            let mut cubed = [0u32; SIFT_COL_MAX_COLS];
            let minor = sift_col_format_minor.load(core::sync::atomic::Ordering::Relaxed);
            let scan_res = (|| -> Result<(), SiftError> {
                for i in 0..(n as usize) {
                    let seg = cseg_open_impl(index, in_segs.add(i), cx)?;
                    units += (*seg).nsb;
                    let mut census = SiftCPaggCensusC::default();
                    sift_rs_cseg_pre_census(seg, rel.pagg, minor, 0, &mut census)?;
                    for d in 0..(pagg.ndims as usize) {
                        if !pagg.dim[d].cal {
                            cubed[pagg.dim[d].leaf as usize] += census.dim[d];
                        }
                    }
                    cseg_close_impl(seg)?;
                    host_mcxt_reset(cx)?;
                }
                Ok(())
            })();
            let _ = sift_r3_mcxt_delete(cx, ptr::null_mut());
            scan_res?;
            let mut heap = ptr::null_mut();
            host_out(false, |output, err| {
                sift_r3_kc_open_heap(index, false, &mut heap, output, err)
            })?;
            let mut list = String::new();
            let mut added = false;
            let ncols = (*rel.schema).ncols as usize;
            let pick_res = (|| -> Result<(), SiftError> {
                for (c, &cubed_c) in cubed.iter().enumerate().take(ncols) {
                    let d = &*(*rel.schema).cols.add(c);
                    if pagg.set[c] {
                        append_name(&mut list, cstr_to_str(sift_r3_kc_leaf_name(index, d.attno)));
                    } else if units > 0
                        && u64::from(cubed_c) * 100 < u64::from(units) * SIFT_COL_AUTO_ADD_PCT
                        && key_shaped_impl(heap, index, rel.schema, d)?
                    {
                        append_name(&mut list, cstr_to_str(sift_r3_kc_leaf_name(index, d.attno)));
                        added = true;
                    }
                }
                Ok(())
            })();
            let _ = sift_r3_kc_close_heap(heap, false, ptr::null_mut());
            pick_res?;
            if added {
                set_chosen(index, &list)?;
            }
            *out = added;
            Ok(())
        }
    }
}

/// # Safety
/// All pointers must be valid.
pub unsafe fn sift_rs_col_pagg_rewrite(
    index: *mut HostRel,
    in_segs: *const SiftSegEntry,
    n: c_int,
    spec: *mut SiftCPaggSpecC,
) -> Result<(), SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        {
            let rel = crate::leaf::pg::keycols_info(index)?;
            *spec = *rel.pagg;
            let sr = &mut *spec;
            if sift_col_format_minor.load(core::sync::atomic::Ordering::Relaxed)
                < i32::from(SIFT_COL_FORMAT_PRESENCE)
                || (get_opt_string(crate::col::am::tramps::sift_col_options_key_columns(index))
                    .is_some()
                    && !sr.keyauto)
            {
                return Ok(());
            }
            let flags = super::kc_opt_flags(index);
            let (_ko_auto, _kc_auto, dl_auto, _rk_on, _arrlen, _has_scope) = (
                flags.ko_auto,
                flags.kc_auto,
                flags.dl_auto,
                flags.rk_on,
                flags.arrlen,
                flags.has_scope,
            );
            let cur = sift_r3_mcxt_current();
            let cx: *mut HostMemCtx = host_out(ptr::null_mut(), |output, err| {
                sift_r3_mcxt_create(cur, c"sift_col rewrite keys".as_ptr(), false, output, err)
            })?;
            let ncols = (*rel.schema).ncols as usize;
            let mut kept = false;
            let scan_res = (|| -> Result<(), SiftError> {
                for i in 0..(n as usize) {
                    let seg = cseg_open_impl(index, in_segs.add(i), cx)?;
                    for l in 0..ncols {
                        let def = &*(*rel.schema).cols.add(l);
                        if !sr.set[l] && !sr.hll[l] && sift_cset_pres_leaf_ok(rel.schema, def) {
                            let kinds = sift_pg_base::guard::result_out(0u32, |output| {
                                sift_rs_cseg_set_kinds(seg, l as c_int, output)
                            })?;
                            if kinds != 0 {
                                sr.set[l] = true;
                                sr.pres[l] = true;
                                sr.lookup[l] |= dl_auto;
                                kept = true;
                            }
                        }
                    }
                    cseg_close_impl(seg)?;
                    host_mcxt_reset(cx)?;
                }
                Ok(())
            })();
            let _ = sift_r3_mcxt_delete(cx, ptr::null_mut());
            scan_res?;
            if kept {
                sr.keyauto = true;
                sift_r3_kc_ktab_spec(rel.schema, spec)?;
            }
            Ok(())
        }
    }
}

/// # Safety
/// All pointers must be valid.
pub unsafe fn sift_rs_col_auto_keys_report(index: *mut HostRel) -> Result<(), SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        {
            let rel = crate::leaf::pg::keycols_info(index)?;
            let spec = &*rel.pagg;
            let cur = sift_r3_mcxt_current();
            let cx: *mut HostMemCtx = host_out(ptr::null_mut(), |output, err| {
                sift_r3_mcxt_create(cur, c"sift_col auto keys".as_ptr(), false, output, err)
            })?;
            let snap: *mut sift_abi::HostSnap = host_out(ptr::null_mut(), |output, err| {
                sift_rs_col_dir_read(index, 0, false, ptr::null(), output, err)
            })?
            .cast();
            let mut nsegs: c_int = 0;
            let segs = sift_r3_dir_segs(snap.cast(), &mut nsegs);
            let minor = sift_col_format_minor.load(core::sync::atomic::Ordering::Relaxed);
            let mut units = 0u32;
            let mut have = [0u32; SIFT_COL_MAX_COLS];
            let mut cubed = [0u32; SIFT_COL_MAX_COLS];
            let scan_res = (|| -> Result<(), SiftError> {
                for e in sift_pg_base::guard::opt_slice(segs, nsegs.max(0) as usize) {
                    if e.kind != SIFT_SEG_IMMUTABLE || (e.flags & SIFT_SEG_SCOPE) != 0 {
                        continue;
                    }
                    let seg = cseg_open_impl(index, e, cx)?;
                    let (nsb, ncols) = ((*seg).nsb, (*(*seg).schema).ncols as usize);
                    units += nsb;
                    let mut census = SiftCPaggCensusC::default();
                    sift_rs_cseg_pre_census(seg, rel.pagg, minor, 0, &mut census)?;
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
                            let blob = cseg_set_impl(seg, l as c_int, u, &mut len)?;
                            if !blob.is_null() && len > 0 {
                                let k = *blob;
                                if matches!(
                                    k,
                                    SIFT_CSET_PRES
                                        | SIFT_CSET_PLIST
                                        | SIFT_CSET_RUNS
                                        | SIFT_CSET_BLOOM
                                ) {
                                    *hslot += 1;
                                }
                            }
                        }
                    }
                    cseg_close_impl(seg)?;
                    host_mcxt_reset(cx)?;
                }
                Ok(())
            })();
            let _ = sift_r3_mcxt_delete(cx, ptr::null_mut());
            crate::execution_kernels::sift_dir_free(snap.cast());
            scan_res?;
            let ncols = (*rel.schema).ncols as usize;
            let mut kept = String::new();
            let mut left = String::new();
            for l in 0..ncols {
                if !spec.pres[l] {
                    continue;
                }
                let d = &*(*rel.schema).cols.add(l);
                let name = cstr_to_str(sift_r3_kc_leaf_name(index, d.attno));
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
                set_chosen(index, &kept)?;
            }
            Ok(())
        }
    }
}
