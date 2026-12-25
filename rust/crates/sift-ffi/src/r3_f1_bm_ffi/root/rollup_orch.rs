//! Rust orchestration for Format 1 rollup census & cap reporting (`stale_segments`,
//! `sift_col_caps`, `cube_left_out` from `src/col/f1/rollup.c`).

use core::ffi::{CStr, c_char, c_int, c_void};
use core::mem::MaybeUninit;
use core::ptr;

use sift_abi::format::SIFT_SEG_IMMUTABLE;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::am_table_ffi::col_api::{SiftColDef, SiftColSchema};
use crate::am_table_ffi::f1_setsum::SiftCSetC;
use crate::am_table_ffi::f1_setsum_query::sift_cset_open;
use crate::ffi_guard;
use crate::flip1_bm25::SiftSegEntry;
use crate::flip2_f1::pagg_opt::{sift_cpagg_cal_missing, sift_cpagg_dim_ok};
use crate::flip2_f1::pagg_types::{SiftCPaggCensusC, SiftCPaggSpecC};
use crate::guard::host_try;
use crate::r3_col_ffi::pg_prim::{
    sift_cpg_mcxt_create, sift_cpg_mcxt_current, sift_host_pg_mcxt_delete, sift_host_pg_mcxt_reset,
};
use crate::r3_f1_bm_ffi::root::choices_cube_ffi::sift_rs_col_format_caps;
use crate::r3_f1_bm_ffi::seg::SiftColSegmentC;
use crate::r3_f1_bm_ffi::seg::prune::{sift_rs_cseg_pre_census, sift_rs_cseg_pre_stale};
use crate::r3_f1_bm_ffi::seg::seg_core_ffi::{sift_rs_cseg_close, sift_rs_cseg_open};
use crate::r3_f1_bm_ffi::seg::sets_ffi::sift_rs_cseg_set;
use crate::r3_f1_bm_ffi::seg::zone_prune::sift_rs_cseg_kinds_exact;

const SIFT_SEG_SCOPE: u16 = 0x0008;
const SIFT_COL_FORMAT_SETS: c_int = 10;
const SIFT_COL_FORMAT_PRESENCE: c_int = 15;
const SIFT_COL_FORMAT_ROWS: c_int = 9;
const SIFT_COL_FORMAT_MAX_READ: u8 = 55;
const SIFT_COL_MAX_COLS: usize = 128;
const SIFT_PAGG_MAX_DIMS: usize = 16;
const SIFT_PAGG_MAX_ROLLUPS: usize = 8;
const SIFT_CSET_BLOOM: u8 = 2;
const SIFT_CSET_PRES: u8 = 3;
const SIFT_CSET_PLIST: u8 = 4;
const SIFT_CSET_RUNS: u8 = 5;

pub type ChoiceFn = unsafe extern "C" fn(ctx: *mut c_void, id: *const c_char, val: *const c_char);
pub type LeafLabelFn =
    unsafe extern "C" fn(index: *mut c_void, d: *const SiftColDef) -> *const c_char;
pub type IsDoneFn = unsafe extern "C" fn(index: *mut c_void, seg_gen: u64, hash: u32) -> bool;

/// Collects stale immutable segment generations for `sift.col_refresh()`.
///
/// # Safety
/// `index`, `spec`, `segs[..nsegs]`, `gens_out[..nsegs]`, `n_out`, and `err` must be valid.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_col_rollup_stale_segs(
    index: *mut c_void,
    spec: *const SiftCPaggSpecC,
    segs: *const SiftSegEntry,
    nsegs: c_int,
    format_minor: c_int,
    opt_hash: u32,
    is_done_fn: IsDoneFn,
    gens_out: *mut u64,
    n_out: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: creates scratch context for segment census.
        let cur = unsafe { sift_cpg_mcxt_current() };
        let mut cx = ptr::null_mut();
        host_try(|eb| unsafe {
            sift_cpg_mcxt_create(cur, c"sift_col refresh census".as_ptr(), false, &mut cx, eb)
        })?;
        let max_fmt = if format_minor >= SIFT_COL_FORMAT_PRESENCE {
            SIFT_COL_FORMAT_MAX_READ
        } else {
            format_minor as u8
        };
        let mut n = 0usize;
        let res = (|| -> Result<(), SiftError> {
            for i in 0..(nsegs.max(0) as usize) {
                // SAFETY: `i < nsegs`.
                let e = unsafe { &*segs.add(i) };
                if e.kind != SIFT_SEG_IMMUTABLE
                    || (e.flags & SIFT_SEG_SCOPE) != 0
                    || e.format > max_fmt
                {
                    continue;
                }
                // SAFETY: checks shared rollup-done ring under spinlock in C callback.
                if unsafe { is_done_fn(index, e.seg_gen, opt_hash) } {
                    continue;
                }
                let mut seg: *mut SiftColSegmentC = ptr::null_mut();
                // SAFETY: opens segment, runs preagg census and staleness check, then closes.
                host_try(|eb| unsafe { sift_rs_cseg_open(index, e, cx, &mut seg, eb) })?;
                let mut c = MaybeUninit::<SiftCPaggCensusC>::zeroed();
                let mut stale = false;
                let r1 = host_try(|eb| unsafe {
                    sift_rs_cseg_pre_census(seg, spec, format_minor, 0, c.as_mut_ptr(), eb)
                });
                let r2 = if r1.is_ok() {
                    host_try(|eb| unsafe {
                        sift_rs_cseg_pre_stale(seg, spec, format_minor, c.as_ptr(), &mut stale, eb)
                    })
                } else {
                    Ok(())
                };
                let r3 = host_try(|eb| unsafe { sift_rs_cseg_close(seg, eb) });
                let r4 = host_try(|eb| unsafe { sift_host_pg_mcxt_reset(cx, eb) });
                r1?;
                r2?;
                r3?;
                r4?;
                if stale {
                    // SAFETY: `n < nsegs`.
                    unsafe { *gens_out.add(n) = e.seg_gen };
                    n += 1;
                }
            }
            Ok(())
        })();
        let del = host_try(|eb| unsafe { sift_host_pg_mcxt_delete(cx, eb) });
        res?;
        del?;
        // SAFETY: `n_out` is writable.
        unsafe { *n_out = n as c_int };
        Ok(())
    })
}

/// Computes and emits `sift_col_caps` choice notices directly in Rust.
///
/// # Safety
/// All pointers must be valid per C-ABI contract.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_col_caps_run(
    index: *mut c_void,
    sc: *const SiftColSchema,
    spec: *const SiftCPaggSpecC,
    segs: *const SiftSegEntry,
    nsegs: c_int,
    format_minor: c_int,
    label_fn: LeafLabelFn,
    add_fn: ChoiceFn,
    ctx: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: reads `spec` and `sc` fields.
        let (sp, ncols) = unsafe { (&*spec, (*sc).ncols as usize) };
        let mut left = String::new();
        let mut nleft = 0usize;
        if !sp.fixed && !sp.off {
            for c in 0..ncols {
                let mut have = false;
                for d in 0..(sp.ndims as usize) {
                    if c_int::from(sp.dim[d].leaf) == c as c_int && !sp.dim[d].cal {
                        have = true;
                        break;
                    }
                }
                // SAFETY: checks schema column eligibility.
                let def = unsafe { (*sc).cols.add(c) };
                if !have && unsafe { (*def).parent < 0 && sift_cpagg_dim_ok(sc, def) } {
                    // SAFETY: fetches leaf label from index descriptor.
                    let lbl = unsafe { CStr::from_ptr(label_fn(index, def)) }
                        .to_str()
                        .unwrap_or("");
                    if nleft > 0 {
                        left.push_str(", ");
                    }
                    left.push('"');
                    left.push_str(lbl);
                    left.push('"');
                    nleft += 1;
                }
            }
        }
        let mut any = (sp.fixed && sp.ndims > 0) || nleft > 0;
        for c in 0..SIFT_COL_MAX_COLS {
            any |= sp.set[c] || sp.pres[c];
        }
        for r in 0..(sp.nrollups as usize) {
            any |= sp.rollup[r].list < 0;
        }
        if !any && !sp.cal_all {
            return Ok(());
        }
        // SAFETY: creates scratch context for cap census.
        let cur = unsafe { sift_cpg_mcxt_current() };
        let mut cx = ptr::null_mut();
        host_try(|eb| unsafe {
            sift_cpg_mcxt_create(cur, c"sift_col cap report".as_ptr(), false, &mut cx, eb)
        })?;
        let mut units = 0u32;
        let mut sets_units = 0u32;
        let mut pres_units = 0u32;
        let mut rows_units = 0u32;
        let mut with_dim = [0u32; SIFT_PAGG_MAX_DIMS];
        let mut with_roll = [0u32; SIFT_PAGG_MAX_ROLLUPS];
        let mut bloom = [0u32; SIFT_COL_MAX_COLS];
        let mut no_set = [0u32; SIFT_COL_MAX_COLS];
        let mut no_pres = [0u32; SIFT_COL_MAX_COLS];

        let res = (|| -> Result<(), SiftError> {
            for i in 0..(nsegs.max(0) as usize) {
                // SAFETY: `i < nsegs`.
                let e = unsafe { &*segs.add(i) };
                if e.kind != SIFT_SEG_IMMUTABLE {
                    continue;
                }
                let step = unsafe {
                    crate::r3_f1_bm_ffi::seg::with_open_seg(index, e, cx, |seg| {
                        let mut exact_kinds = false;
                        let mut c = MaybeUninit::<SiftCPaggCensusC>::zeroed();
                        host_try(|eb| sift_rs_cseg_kinds_exact(seg, &mut exact_kinds, eb))?;
                        let sets_ok = exact_kinds && format_minor >= SIFT_COL_FORMAT_SETS;
                        let pres_ok = exact_kinds && format_minor >= SIFT_COL_FORMAT_PRESENCE;
                        let rows_ok = exact_kinds && format_minor >= SIFT_COL_FORMAT_ROWS;
                        host_try(|eb| {
                            sift_rs_cseg_pre_census(seg, spec, format_minor, 0, c.as_mut_ptr(), eb)
                        })?;
                        let (cv, nsb, s_ncols) =
                            (c.assume_init(), (*seg).nsb, (*(*seg).schema).ncols as usize);
                        units += nsb;
                        if sets_ok {
                            sets_units += nsb;
                        }
                        if pres_ok {
                            pres_units += nsb;
                        }
                        if rows_ok {
                            rows_units += nsb;
                        }
                        for d in 0..(sp.ndims as usize) {
                            with_dim[d] += cv.dim[d];
                        }
                        for r in 0..(sp.nrollups as usize) {
                            if rows_ok {
                                with_roll[r] += cv.roll[r];
                            }
                        }
                        for l in 0..s_ncols {
                            if !sp.set[l] && !sp.pres[l] {
                                continue;
                            }
                            for u in 0..nsb {
                                let mut len = 0u32;
                                let mut blob = ptr::null();
                                host_try(|eb| {
                                    sift_rs_cseg_set(seg, l as c_int, u, &mut len, &mut blob, eb)
                                })?;
                                let mut s = MaybeUninit::<SiftCSetC>::zeroed();
                                let open =
                                    !blob.is_null() && sift_cset_open(blob, len, s.as_mut_ptr());
                                if open {
                                    let sv = s.assume_init();
                                    if sv.kind == SIFT_CSET_BLOOM {
                                        bloom[l] += 1;
                                    }
                                    if sp.pres[l]
                                        && pres_ok
                                        && !matches!(
                                            sv.kind,
                                            SIFT_CSET_PRES | SIFT_CSET_PLIST | SIFT_CSET_RUNS
                                        )
                                    {
                                        no_pres[l] += 1;
                                    }
                                } else {
                                    if sp.set[l] && sets_ok {
                                        no_set[l] += 1;
                                    }
                                    if sp.pres[l] && pres_ok {
                                        no_pres[l] += 1;
                                    }
                                }
                            }
                        }
                        Ok(())
                    })
                };
                let rs = host_try(|eb| unsafe { sift_host_pg_mcxt_reset(cx, eb) });
                step?;
                rs?;
            }
            let mut dim_lbls = [ptr::null::<c_char>(); SIFT_PAGG_MAX_DIMS];
            for d in 0..(sp.ndims as usize) {
                // SAFETY: looks up label for dim leaf.
                dim_lbls[d] = unsafe { label_fn(index, (*sc).cols.add(sp.dim[d].leaf as usize)) };
            }
            let mut col_lbls = [ptr::null::<c_char>(); SIFT_COL_MAX_COLS];
            for l in 0..ncols {
                // SAFETY: looks up label for leaf `l`.
                col_lbls[l] = unsafe { label_fn(index, (*sc).cols.add(l)) };
            }
            let mut roll_strs = Vec::with_capacity(sp.nrollups as usize);
            let mut roll_lbls = [ptr::null::<c_char>(); SIFT_PAGG_MAX_ROLLUPS];
            let mut roll_is_rows = [false; SIFT_PAGG_MAX_ROLLUPS];
            for r in 0..(sp.nrollups as usize) {
                roll_is_rows[r] = sp.rollup[r].list < 0;
                if roll_is_rows[r] {
                    let mut s = String::new();
                    for j in 0..(sp.rollup[r].ndims as usize) {
                        if j > 0 {
                            s.push_str(", ");
                        }
                        // SAFETY: looks up rollup dim leaf label.
                        let lbl = unsafe {
                            CStr::from_ptr(label_fn(
                                index,
                                (*sc).cols.add(sp.rollup[r].dim[j] as usize),
                            ))
                        }
                        .to_str()
                        .unwrap_or("");
                        s.push_str(lbl);
                    }
                    s.push('\0');
                    roll_strs.push(s);
                    roll_lbls[r] = roll_strs.last().unwrap().as_ptr().cast();
                } else {
                    roll_lbls[r] = c"".as_ptr();
                }
            }
            let call_fmt = |dst: *mut c_char, cap: usize| unsafe {
                sift_rs_col_format_caps(
                    units,
                    sets_units,
                    pres_units,
                    rows_units,
                    sp.fixed,
                    sp.keyauto,
                    sp.ndims,
                    dim_lbls.as_ptr(),
                    with_dim.as_ptr(),
                    ncols as c_int,
                    col_lbls.as_ptr(),
                    sp.pres.as_ptr(),
                    bloom.as_ptr(),
                    no_set.as_ptr(),
                    no_pres.as_ptr(),
                    sp.nrollups,
                    roll_lbls.as_ptr(),
                    roll_is_rows.as_ptr(),
                    with_roll.as_ptr(),
                    dst,
                    cap,
                )
            };
            let need = call_fmt(ptr::null_mut(), 0);
            let mut flat = vec![0u8; need.max(1)];
            call_fmt(flat.as_mut_ptr().cast(), flat.len());
            let mut pos = 0usize;
            while pos < flat.len() && flat[pos] != 0 {
                let id_start = pos;
                while pos < flat.len() && flat[pos] != 0 {
                    pos += 1;
                }
                pos += 1;
                let val_start = pos;
                while pos < flat.len() && flat[pos] != 0 {
                    pos += 1;
                }
                pos += 1;
                // SAFETY: both slices are NUL-terminated inside `flat`.
                unsafe {
                    add_fn(
                        ctx,
                        flat.as_ptr().add(id_start).cast(),
                        flat.as_ptr().add(val_start).cast(),
                    );
                }
            }
            let mut missing = [0; SIFT_COL_MAX_COLS];
            let ncal = if sp.cal_all {
                // SAFETY: collects missing calendar columns.
                (unsafe {
                    sift_cpagg_cal_missing(
                        sc,
                        spec,
                        missing.as_mut_ptr(),
                        SIFT_COL_MAX_COLS as c_int,
                    )
                }) as usize
            } else {
                0
            };
            if nleft > 0 || ncal > 0 {
                let mut what = left;
                for &m in missing.iter().take(ncal.min(SIFT_COL_MAX_COLS)) {
                    if !what.is_empty() {
                        what.push_str(", ");
                    }
                    // SAFETY: looks up missing calendar leaf label.
                    let lbl =
                        unsafe { CStr::from_ptr(label_fn(index, (*sc).cols.add(m as usize))) }
                            .to_str()
                            .unwrap_or("");
                    what.push_str(lbl);
                }
                what.push('\0');
                // SAFETY: emits `cube-columns-left-out` choice notice.
                unsafe {
                    add_fn(ctx, c"cube-columns-left-out".as_ptr(), what.as_ptr().cast());
                }
            }
            Ok(())
        })();
        let del = host_try(|eb| unsafe { sift_host_pg_mcxt_delete(cx, eb) });
        res?;
        del
    })
}
