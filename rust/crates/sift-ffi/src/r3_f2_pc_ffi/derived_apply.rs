//! Live C-ABI cutover replacing `src/col/f2/derived/dirty_apply.c`, backed by
//! `sift-f2-derived`.

use crate::f2c_preagg_derived_ffi::derived_budget::sift_derived_progress_carried;
use core::ffi::{c_int, c_void};

use sift_abi::{SiftErrBuf, SiftStatus};

use crate::f2_derived_compact_ffi::SiftPartDesc;
#[cfg(feature = "testing")]
use crate::f2c_preagg_derived_ffi::sift_preagg_refresh_stats;
use crate::ffi_guard;

const SIFT_AM_PREAGG: c_int = 6;
const SIFT_DPART_CLEAN_CARRY: c_int = 0;
const SIFT_DPART_UNSETTLED_CARRY: c_int = 1;
const SIFT_DPART_DEFERRED_CARRY: c_int = 2;
const SIFT_DPART_DEFERRED_PENDING: c_int = 3;
const SIFT_DERIVED_GLOBAL_MEMBER: u32 = 1 << 2;
const SIFT_DERIVED_UNSETTLED_DV: u32 = 1 << 6;
const OFF_REC_SRC_DV_GEN: usize = 16;
const OFF_REC_SRC_NDEAD: usize = 24;
const OFF_REC_FLAGS: usize = 28;
const SIZEOF_DERIVED_REC: usize = 384;
const SIZEOF_SPART: usize = 320;
#[cfg(feature = "testing")]
const OFF_OPS_KIND: usize = 0;
const OFF_OPS_MERGE_PART: usize = 104;
const OFF_BUILD_BUDGET: usize = 336;
const OFF_BUILD_REUSED_BATCHES: usize = 392;
const OFF_BUILD_GLOBAL_INVALIDATED: usize = 512;
const OFF_LEDGER_N: usize = 264;

use crate::f2c_preagg_derived_ffi::derived_ledger_api::{
    sift_derived_append_carried, sift_derived_carry_records, sift_derived_lower,
    sift_derived_next_record,
};
use crate::f2c_preagg_derived_ffi::host_try::host_try_unit;

use crate::core_runtime::spool_ffi::{sift_spool_budget, sift_spool_write};

#[inline]
unsafe fn sift_r3_derived_lower_try(
    previous: *const c_void,
    src_gen: u64,
    out_pos: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: zero-Drop closure inside `SIFT_HOST_TRY`.
    unsafe {
        *out_pos = 0;
        host_try_unit(err, || {
            *out_pos = sift_derived_lower(previous.cast(), src_gen);
        })
    }
}

#[inline]
unsafe fn sift_r3_derived_next_record_try(
    previous: *const c_void,
    src_gen: u64,
    pos: *mut c_int,
    kept: *mut u8,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: zero-Drop closure inside `SIFT_HOST_TRY`.
    unsafe {
        *ok_out = false;
        host_try_unit(err, || {
            *ok_out = sift_derived_next_record(previous.cast(), src_gen, pos, kept.cast());
        })
    }
}

#[inline]
unsafe fn sift_r3_derived_append_carried_try(
    build: *mut c_void,
    rec: *const u8,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: zero-Drop closure inside `SIFT_HOST_TRY`.
    unsafe {
        host_try_unit(err, || {
            sift_derived_append_carried(build, rec.cast());
        })
    }
}

#[inline]
unsafe fn sift_r3_derived_carry_records_try(
    previous: *const c_void,
    s: *const c_void,
    pos: *mut c_int,
    build: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: zero-Drop closure inside `SIFT_HOST_TRY`.
    unsafe {
        host_try_unit(err, || {
            sift_derived_carry_records(previous.cast(), s.cast(), pos, build);
        })
    }
}

#[inline]
unsafe fn sift_r3_derived_spool_write_try(
    pending: *mut *mut c_void,
    budget: u64,
    s: *const c_void,
    len: usize,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: zero-Drop closure inside `SIFT_HOST_TRY`.
    unsafe {
        host_try_unit(err, || {
            if (*pending).is_null() {
                *pending = sift_spool_budget(budget as usize);
            }
            sift_spool_write(*pending, s, len);
        })
    }
}

/// # Safety
/// Called via `SIFT_RS_CALL` trampoline for `sift_derived_apply_carried_disp`.
#[allow(clippy::too_many_arguments)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_derived_apply_carried_disp(
    disp: c_int,
    ops: *const c_void,
    previous: *const c_void,
    s: *const c_void,
    old: *const u8,
    by_granule: bool,
    pos: *mut c_int,
    build: *mut c_void,
    pending: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `s` starts with `SiftPartDesc`.
        let sp = unsafe { *s.cast::<SiftPartDesc>() };
        if disp == SIFT_DPART_UNSETTLED_CARRY {
            if !old.is_null() {
                // SAFETY: `old` is a valid `SiftDerivedRecord`.
                let oflags = unsafe { old.add(OFF_REC_FLAGS).cast::<u32>().read() };
                if (oflags & SIFT_DERIVED_GLOBAL_MEMBER) != 0 {
                    // SAFETY: writes `build->global_member_invalidated`.
                    unsafe {
                        build
                            .cast::<u8>()
                            .add(OFF_BUILD_GLOBAL_INVALIDATED)
                            .cast::<bool>()
                            .write(true);
                    }
                }
            }
            let mut cur_pos: c_int = 0;
            crate::guard::host_try(|eb| {
                // SAFETY: wraps `sift_derived_lower` in `SIFT_HOST_TRY`.
                unsafe { sift_r3_derived_lower_try(previous, sp.part_gen, &mut cur_pos, eb) }
            })?;
            let mut kept = [0u8; SIZEOF_DERIVED_REC];
            loop {
                let mut ok = false;
                crate::guard::host_try(|eb| {
                    // SAFETY: wraps `sift_derived_next_record` in `SIFT_HOST_TRY`.
                    unsafe {
                        sift_r3_derived_next_record_try(
                            previous,
                            sp.part_gen,
                            &mut cur_pos,
                            kept.as_mut_ptr(),
                            &mut ok,
                            eb,
                        )
                    }
                })?;
                if !ok {
                    break;
                }
                // SAFETY: updates `kept.link` fields.
                unsafe {
                    let kp = kept.as_mut_ptr();
                    kp.add(OFF_REC_SRC_DV_GEN).cast::<u64>().write(sp.dv_gen);
                    kp.add(OFF_REC_SRC_NDEAD).cast::<u32>().write(0);
                    let fp = kp.add(OFF_REC_FLAGS).cast::<u32>();
                    fp.write(SIFT_DERIVED_UNSETTLED_DV | (fp.read() & !SIFT_DERIVED_GLOBAL_MEMBER));
                }
                crate::guard::host_try(|eb| {
                    // SAFETY: wraps `sift_derived_append_carried` in `SIFT_HOST_TRY`.
                    unsafe { sift_r3_derived_append_carried_try(build, kept.as_ptr(), eb) }
                })?;
                if !by_granule {
                    break;
                }
            }
            // SAFETY: pure Rust progress helper + counter update.
            unsafe {
                sift_derived_progress_carried(build.cast(), sp.nrows);
                let rp = build
                    .cast::<u8>()
                    .add(OFF_BUILD_REUSED_BATCHES)
                    .cast::<u64>();
                rp.write(rp.read().wrapping_add(1));
            }
            #[cfg(feature = "testing")]
            unsafe {
                // SAFETY: single-backend test counter.
                sift_preagg_refresh_stats.summary_granules_reused += i64::from(sp.ngranules);
            }
            return Ok(());
        }
        if disp == SIFT_DPART_CLEAN_CARRY || disp == SIFT_DPART_DEFERRED_CARRY {
            let mut local_pos: c_int = 0;
            let pos_ptr = if !pos.is_null() {
                pos
            } else {
                crate::guard::host_try(|eb| {
                    // SAFETY: wraps `sift_derived_lower` in `SIFT_HOST_TRY`.
                    unsafe { sift_r3_derived_lower_try(previous, sp.part_gen, &mut local_pos, eb) }
                })?;
                &mut local_pos
            };
            if disp == SIFT_DPART_CLEAN_CARRY {
                // SAFETY: increments `build->reused_batches`.
                unsafe {
                    let rp = build
                        .cast::<u8>()
                        .add(OFF_BUILD_REUSED_BATCHES)
                        .cast::<u64>();
                    rp.write(rp.read().wrapping_add(1));
                }
                #[cfg(feature = "testing")]
                unsafe {
                    // SAFETY: reads `ops->kind` and updates test stat.
                    let kind = ops.cast::<u8>().add(OFF_OPS_KIND).cast::<c_int>().read();
                    if kind == SIFT_AM_PREAGG {
                        sift_preagg_refresh_stats.summary_granules_reused +=
                            i64::from(sp.ngranules);
                    }
                }
            }
            crate::guard::host_try(|eb| {
                // SAFETY: wraps `sift_derived_carry_records` in `SIFT_HOST_TRY`.
                unsafe { sift_r3_derived_carry_records_try(previous, s, pos_ptr, build, eb) }
            })?;
            return Ok(());
        }
        if disp == SIFT_DPART_DEFERRED_PENDING && !previous.is_null() {
            // SAFETY: reads `ops->merge_part` and `previous->n`.
            let (has_merge, prev_n) = unsafe {
                (
                    !ops.cast::<u8>()
                        .add(OFF_OPS_MERGE_PART)
                        .cast::<*const c_void>()
                        .read()
                        .is_null(),
                    previous
                        .cast::<u8>()
                        .add(OFF_LEDGER_N)
                        .cast::<c_int>()
                        .read(),
                )
            };
            if has_merge && prev_n > 0 {
                // SAFETY: reads `build->budget`.
                let budget = unsafe {
                    build
                        .cast::<u8>()
                        .add(OFF_BUILD_BUDGET)
                        .cast::<u64>()
                        .read()
                };
                crate::guard::host_try(|eb| {
                    // SAFETY: wraps `sift_spool_budget` + `sift_spool_write` in `SIFT_HOST_TRY`.
                    unsafe {
                        sift_r3_derived_spool_write_try(pending, budget / 16, s, SIZEOF_SPART, eb)
                    }
                })?;
            }
        }
        let _ = SIFT_AM_PREAGG;
        Ok(())
    })
}
