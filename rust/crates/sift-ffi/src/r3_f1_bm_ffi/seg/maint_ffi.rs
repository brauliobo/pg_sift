//! Format 1 segment maintenance FFI entrypoints (`src/col/f1/seg/maint.c` part 1).

use super::maint::*;
use crate::c_host::sift_host_check_interrupts;
use crate::flip2_f1::batch::sift_cbatch_create;
use crate::flip2_f1::unit_read::{sift_cunit_parse, sift_rs_cunit_keys};
use crate::flip2_f1::{SIFT_COL_UNIT_MAX_ROWS, SIFT_COLZ_OVERFLOW, SiftCUnitViewC, SiftColBatchC};
use crate::r3_f1_bm_ffi::abi::{
    SIFT_SEG_SCOPE, SiftMemTrackerC, sift_r3_mem_assert_within, sift_r3_mem_init_sub,
};
use crate::r3_f1_bm_ffi::seg::seg_core::{
    cseg_close_impl, cseg_live_impl, cseg_unit_impl, cseg_unit_view_impl, unit_dirty_impl,
};
use crate::r3_f1_bm_ffi::seg::zone_prune::zone_arrays_impl;
use crate::r3_f1_bm_ffi::seg::{SiftColSegmentC, seg_corrupt};
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;

/* ---------- FFI entrypoints ---------- */

/// FFI entrypoint for `sift_cseg_decode_unit_freeze` / `_unit` / `_leaves`.
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_cseg_decode_unit(
    seg: *mut SiftColSegmentC,
    u: u32,
    dst: *mut SiftColBatchC,
    want: *const bool,
    freeze: *const c_void,
    arg: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `decode_unit_impl`, `null`.
        unsafe { decode_unit_impl(seg, u, dst, want, ptr::null(), 0, freeze, arg) }
    })
}

unsafe fn mark_dead_and_check(
    seg: *mut SiftColSegmentC,
    r: &super::SiftColSBRefC,
    dead: &[u64],
) -> Result<(), SiftError> {
    // SAFETY: `seg.hdr` is valid.
    let sbidx = r.id - unsafe { (*(*seg).hdr).sb_lo };
    crate::guard::host_try(|eb| {
        // SAFETY: clears dead rows in `sbidx`.
        unsafe { sift_r3_mark_dirty_clear(seg, sbidx, dead.as_ptr(), dead.len() as c_int, eb) }
    })?;
    // SAFETY: checks interrupts via `SIFT_HOST_TRY`.
    crate::guard::host_try(|eb| unsafe { sift_host_check_interrupts(eb) })
}

unsafe fn walk_live_key_units(
    seg: *mut SiftColSegmentC,
    keys: *const u64,
    n: u32,
    idx: *const c_void,
    mut on_unit: impl FnMut(u32, &[u32], &[u64]) -> Result<(), SiftError>,
) -> Result<(), SiftError> {
    let cap = (n.min(SIFT_COL_UNIT_MAX_ROWS) as usize).max(1);
    let mut rows = vec![0u32; cap];
    let mut at = vec![0u64; cap];
    let mut live = vec![0u64; crate::r3_f1_bm_ffi::seg::net::col_nwords(SIFT_COL_UNIT_MAX_ROWS)];
    let kslice = if n == 0 {
        &[][..]
    } else {
        // SAFETY: `keys` covers `n` elements.
        unsafe { core::slice::from_raw_parts(keys, n as usize) }
    };
    // SAFETY: `seg` is valid.
    let nsb = unsafe { (*seg).nsb };
    for u in 0..nsb {
        // SAFETY: zero-init `SiftCUnitViewC`.
        let mut v: SiftCUnitViewC = unsafe { core::mem::zeroed() };
        // SAFETY: resolves live matching rows for unit `u`.
        let nl = unsafe {
            unit_live_rows(
                seg,
                u,
                kslice,
                idx,
                rows.as_mut_ptr(),
                at.as_mut_ptr(),
                live.as_mut_ptr(),
                &mut v,
            )?
        };
        if nl == 0 {
            continue;
        }
        on_unit(u, &rows[..nl as usize], &at[..nl as usize])?;
    }
    Ok(())
}

/// FFI entrypoint for `sift_cseg_stale_ovf`.
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_cseg_stale_ovf(
    seg: *mut SiftColSegmentC,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: runs inside temporary memory context.
        let stale = unsafe {
            crate::r3_f1_bm_ffi::scope::floor_sample::with_switched_mcxt(
                c"sift_col stale overflow",
                |cx| {
                    let s = &*seg;
                    let live = sift_cbatch_create(cx, s.schema);
                    let ncols = (*s.schema).ncols as usize;
                    let mut stale = false;
                    for u in 0..s.nsb {
                        if stale {
                            break;
                        }
                        let mut decoded = false;
                        for c in 0..ncols {
                            if stale {
                                break;
                            }
                            let z = &*zone_arrays_impl(seg, c as c_int)?;
                            if !z.any_ovf
                                || (*z.flags.add(u as usize) & SIFT_COLZ_OVERFLOW) == 0
                                || !unit_dirty_impl(seg, u)?
                            {
                                continue;
                            }
                            if !decoded {
                                decode_unit_impl(
                                    seg,
                                    u,
                                    live,
                                    ptr::null(),
                                    ptr::null(),
                                    0,
                                    ptr::null(),
                                    ptr::null_mut(),
                                )?;
                                decoded = true;
                            }
                            let col = &*(*live).col.add(c);
                            stale = !vals_have_ovf(col.ovf, col.n);
                        }
                    }
                    Ok(stale)
                },
            )?
        };
        // SAFETY: `out` is valid and within bounds per caller contract.
        unsafe { *out = stale };
        Ok(())
    })
}

/// FFI entrypoint for `sift_cseg_reap_overflow`.
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_cseg_reap_overflow(
    seg: *mut SiftColSegmentC,
    dead_fn: *const c_void,
    arg: *mut c_void,
    out: *mut i64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: runs inside temporary memory context.
        let removed = unsafe {
            crate::r3_f1_bm_ffi::scope::floor_sample::with_switched_mcxt(
                c"sift_col reap overflow",
                |cx| {
                    let mut mt: SiftMemTrackerC = core::mem::zeroed();
                    let budget = crate::c_host::sift_host_mem_budget_bytes(
                        sift_alloc::BudgetClass::MaintMem as u8,
                        1,
                        1,
                    );
                    crate::guard::host_try(|eb| {
                        sift_r3_mem_init_sub(&mut mt, c"col_orphan_sweep".as_ptr(), cx, budget, eb)
                    })?;
                    let s = &*seg;
                    let b = sift_cbatch_create(cx, s.schema);
                    let ncols = (*s.schema).ncols as usize;
                    let mut live =
                        vec![
                            0u64;
                            crate::r3_f1_bm_ffi::seg::net::col_nwords(SIFT_COL_UNIT_MAX_ROWS)
                        ];
                    let mut gone = vec![0u64; SIFT_COL_UNIT_MAX_ROWS as usize];
                    let mut removed = 0i64;
                    for u in 0..s.nsb {
                        let r = &*s.sbdir.add(u as usize);
                        let mut flagged = false;
                        for c in 0..ncols {
                            let z = &*zone_arrays_impl(seg, c as c_int)?;
                            flagged |=
                                z.any_ovf && (*z.flags.add(u as usize) & SIFT_COLZ_OVERFLOW) != 0;
                        }
                        if !flagged {
                            continue;
                        }
                        decode_unit_impl(
                            seg,
                            u,
                            b,
                            ptr::null(),
                            ptr::null(),
                            0,
                            ptr::null(),
                            ptr::null_mut(),
                        )?;
                        crate::guard::host_try(|eb| sift_r3_mem_assert_within(&mut mt, eb))?;
                        cseg_live_impl(seg, u, live.as_mut_ptr())?;
                        let br = &*b;
                        let mut j = 0u32;
                        let mut nd = 0usize;
                        for i in 0..r.nrows {
                            if !bit_test(live.as_ptr(), i) {
                                continue;
                            }
                            if batch_row_ovf(br, j) {
                                let key = *br.keys.add(j as usize);
                                let mut is_dead = false;
                                crate::guard::host_try(|eb| {
                                    sift_r3_call_dead_cb(dead_fn, arg, key, &mut is_dead, eb)
                                })?;
                                if is_dead {
                                    gone[nd] = r.rank_base + u64::from(i);
                                    nd += 1;
                                }
                            }
                            j += 1;
                        }
                        if nd == 0 {
                            continue;
                        }
                        mark_dead_and_check(seg, r, &gone[..nd])?;
                        removed += nd as i64;
                    }
                    cseg_close_impl(seg)?;
                    Ok(removed)
                },
            )?
        };
        // SAFETY: `out` is valid and within bounds per caller contract.
        unsafe { *out = removed };
        let _ = SIFT_BUDGET_MAINT_MEM;
        Ok(())
    })
}

/// FFI entrypoint for `sift_cseg_bulkdelete`.
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_cseg_bulkdelete(
    seg: *mut SiftColSegmentC,
    cb: *const c_void,
    cbstate: *mut c_void,
    stats: *mut c_void,
    out: *mut i64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: `seg` is valid and properly aligned per caller contract.
        let s = unsafe { &*seg };
        let scope = (s.entry.flags & SIFT_SEG_SCOPE) != 0;
        let mut dead = vec![0u64; SIFT_COL_UNIT_MAX_ROWS as usize];
        let mut keys = vec![0u64; SIFT_COL_UNIT_MAX_ROWS as usize];
        let mut live =
            vec![0u64; crate::r3_f1_bm_ffi::seg::net::col_nwords(SIFT_COL_UNIT_MAX_ROWS)];
        let mut removed = 0i64;
        let mut kept_tuples = 0i64;

        for u in 0..s.nsb {
            // SAFETY: `s.sbdir.add` is valid and properly aligned per caller contract.
            let r = unsafe { &*s.sbdir.add(u as usize) };
            let mut len = 0u32;
            // SAFETY: Caller guarantees valid pointers and ABI preconditions for `cseg_unit_impl`.
            let rec = unsafe { cseg_unit_impl(seg, u, &mut len)? };
            // SAFETY: Zero-initialized representation is valid for this C-ABI struct.
            let mut v: SiftCUnitViewC = unsafe { core::mem::zeroed() };
            // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_cunit_parse`.
            if !unsafe { sift_cunit_parse(rec, len, s.schema, &mut v) } || v.nrows != r.nrows {
                return Err(seg_corrupt(format!(
                    "Unit {u} (SB {}) does not parse.",
                    r.id
                )));
            }
            crate::guard::host_try(|eb| {
                // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_rs_cunit_keys`.
                unsafe { sift_rs_cunit_keys(&v, r.id, keys.as_mut_ptr(), eb) }
            })?;
            // SAFETY: Caller guarantees valid pointers and ABI preconditions for `cseg_live_impl`.
            unsafe { cseg_live_impl(seg, u, live.as_mut_ptr())? };
            let mut nd = 0usize;
            for i in 0..r.nrows {
                if ((live[(i / 64) as usize] >> (i % 64)) & 1) == 0 {
                    continue;
                }
                let mut is_dead = false;
                crate::guard::host_try(|eb| {
                    // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_r3_call_dead_cb`.
                    unsafe { sift_r3_call_dead_cb(cb, cbstate, keys[i as usize], &mut is_dead, eb) }
                })?;
                if is_dead {
                    dead[nd] = r.rank_base + u64::from(i);
                    nd += 1;
                } else if !scope {
                    kept_tuples += 1;
                }
            }
            if nd == 0 {
                continue;
            }
            // SAFETY: marks dead rows and checks interrupts.
            unsafe { mark_dead_and_check(seg, r, &dead[..nd])? };
            removed += nd as i64;
        }
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `cseg_close_impl`.
        unsafe { cseg_close_impl(seg)? };
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_r3_bulkdelete_stats_add`.
        unsafe {
            sift_r3_bulkdelete_stats_add(stats, kept_tuples, if scope { 0 } else { removed });
            *out = removed;
        }
        Ok(())
    })
}

/// FFI entrypoint for `sift_cseg_clear_rows`.
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_cseg_clear_rows(
    seg: *mut SiftColSegmentC,
    u: u32,
    rows: *const u32,
    n: u32,
    out: *mut i64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: `seg` is valid and properly aligned per caller contract.
        let s = unsafe { &*seg };
        // SAFETY: `s.sbdir.add` is valid and properly aligned per caller contract.
        let r = unsafe { &*s.sbdir.add(u as usize) };
        let mut live = vec![0u64; crate::r3_f1_bm_ffi::seg::net::col_nwords(r.nrows).max(8)];
        let mut dead: Vec<u64> = Vec::with_capacity(n as usize);
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `cseg_live_impl`.
        unsafe { cseg_live_impl(seg, u, live.as_mut_ptr())? };
        for i in 0..(n as usize) {
            // SAFETY: `rows.add` is valid and within bounds per caller contract.
            let row = unsafe { *rows.add(i) };
            if ((live[(row / 64) as usize] >> (row % 64)) & 1) != 0 {
                dead.push(r.rank_base + u64::from(row));
            }
        }
        if !dead.is_empty() {
            // SAFETY: `s.hdr` is valid and non-null per caller contract.
            let sbidx = r.id - unsafe { (*s.hdr).sb_lo };
            crate::guard::host_try(|eb| {
                // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_r3_mark_dirty_clear`.
                unsafe {
                    sift_r3_mark_dirty_clear(seg, sbidx, dead.as_ptr(), dead.len() as c_int, eb)
                }
            })?;
        }
        // SAFETY: `out` is valid and within bounds per caller contract.
        unsafe { *out = dead.len() as i64 };
        Ok(())
    })
}

/// FFI entrypoint for `sift_cseg_row_keys`.
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_cseg_row_keys(
    seg: *mut SiftColSegmentC,
    u: u32,
    rows: *const u32,
    nrows: u32,
    out: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: Zero-initialized representation is valid for this C-ABI struct.
        let mut v: SiftCUnitViewC = unsafe { core::mem::zeroed() };
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `cseg_unit_view_impl`.
        if !unsafe { cseg_unit_view_impl(seg, u, &mut v)? } {
            // SAFETY: `seg` is valid and non-null per caller contract.
            let id = unsafe { (*(*seg).sbdir.add(u as usize)).id };
            return Err(seg_corrupt(format!("Unit {u} (SB {id}) does not parse.")));
        }
        let sb = if v.keyed {
            0
        } else {
            // SAFETY: `seg` is valid and non-null per caller contract.
            unsafe { (*(*seg).sbdir.add(u as usize)).id }
        };
        crate::guard::host_try(|eb| {
            // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_r3_cunit_row_keys`.
            unsafe { sift_r3_cunit_row_keys(&v, sb, rows, nrows, out, eb) }
        })
    })
}

/// FFI entrypoint for `sift_cseg_find_live`.
///
/// # Safety
/// All pointers must be valid.
pub unsafe fn sift_rs_cseg_find_live(
    seg: *mut SiftColSegmentC,
    keys: *const u64,
    n: u32,
    idx: *const c_void,
    fn_ptr: *const c_void,
    arg: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: walks units with live matching keys and invokes `fn_ptr`.
        unsafe {
            walk_live_key_units(seg, keys, n, idx, |u, rows, at| {
                crate::guard::host_try(|eb| {
                    sift_r3_call_found_cb(
                        fn_ptr,
                        u,
                        rows.as_ptr(),
                        at.as_ptr(),
                        rows.len() as u32,
                        arg,
                        eb,
                    )
                })?;
                crate::guard::host_try(|eb| sift_host_check_interrupts(eb))
            })
        }
    })
}

/// FFI entrypoint for `sift_cseg_clear_keys`.
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_cseg_clear_keys(
    seg: *mut SiftColSegmentC,
    keys: *const u64,
    n: u32,
    out: *mut i64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        let cap = (n.min(SIFT_COL_UNIT_MAX_ROWS) as usize).max(1);
        let mut dead = vec![0u64; cap];
        // SAFETY: `seg` is valid.
        let s = unsafe { &*seg };
        let mut removed = 0i64;
        // SAFETY: walks units with live matching keys and clears matched rows.
        unsafe {
            walk_live_key_units(seg, keys, n, ptr::null(), |u, rows, _at| {
                let r = &*s.sbdir.add(u as usize);
                for (i, &row) in rows.iter().enumerate() {
                    dead[i] = r.rank_base + u64::from(row);
                }
                mark_dead_and_check(seg, r, &dead[..rows.len()])?;
                removed += rows.len() as i64;
                Ok(())
            })?;
            cseg_close_impl(seg)?;
            *out = removed;
        }
        Ok(())
    })
}
