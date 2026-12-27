//! Live C-ABI cutover replacing `src/col/f2/derived/dirty_apply.c`, backed by
//! `sift-f2-derived`.

use crate::host::sift_derived_progress_carried;
use core::ffi::{c_int, c_void};
use sift_pg_base::host_result;

use sift_abi::{SiftErrBuf, SiftStatus};

use crate::f2::storage::abi::{
    OFF_LEDGER_N, OFF_REC_FLAGS, OFF_REC_SRC_DV_GEN, OFF_REC_SRC_NDEAD, SIFT_DERIVED_UNSETTLED_DV,
    SIZEOF_DERIVED_REC, SiftPartDesc,
};
#[cfg(feature = "testing")]
use crate::host::sift_preagg_refresh_stats;

use crate::f2::consts::SIFT_AM_PREAGG;
const SIFT_DPART_CLEAN_CARRY: c_int = 0;
use crate::f2::consts::SIFT_DPART_UNSETTLED_CARRY;
const SIFT_DPART_DEFERRED_CARRY: c_int = 2;
use crate::f2::consts::SIFT_DPART_DEFERRED_PENDING;
use crate::f2::storage::abi::consts::SIFT_DERIVED_GLOBAL_MEMBER;
const SIZEOF_SPART: usize = 320;
#[cfg(feature = "testing")]
const OFF_OPS_KIND: usize = 0;
const OFF_OPS_MERGE_PART: usize = 104;
const OFF_BUILD_BUDGET: usize = 336;
const OFF_BUILD_REUSED_BATCHES: usize = 392;
const OFF_BUILD_GLOBAL_INVALIDATED: usize = 512;

use crate::host::host_try_unit;
use crate::host::{
    sift_derived_append_carried, sift_derived_carry_records, sift_derived_lower,
    sift_derived_next_record,
};

use sift_pg_core::sys::runtime::spool::{sift_spool_budget, sift_spool_write};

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
/// Caller upholds the pointer contract of `sift_derived_apply_carried_disp`.
#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_rs_derived_apply_carried_disp(
    disp: c_int,
    ops: *const c_void,
    previous: *const c_void,
    s: *const c_void,
    old: *const u8,
    by_granule: bool,
    pos: *mut c_int,
    build: *mut c_void,
    pending: &mut *mut c_void,
) -> Result<(), sift_host::SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let sp = *s.cast::<SiftPartDesc>();
        if disp == SIFT_DPART_UNSETTLED_CARRY {
            if !old.is_null() {
                let oflags = old.add(OFF_REC_FLAGS).cast::<u32>().read();
                if (oflags & SIFT_DERIVED_GLOBAL_MEMBER) != 0 {
                    build
                        .byte_add(OFF_BUILD_GLOBAL_INVALIDATED)
                        .cast::<bool>()
                        .write(true);
                }
            }
            let mut cur_pos: c_int = sift_pg_base::guard::host_out(0, |output, eb| {
                sift_r3_derived_lower_try(previous, sp.part_gen, output, eb)
            })?;
            let mut kept = [0u8; SIZEOF_DERIVED_REC];
            loop {
                let ok = sift_pg_base::guard::host_out(false, |output, eb| {
                    sift_r3_derived_next_record_try(
                        previous,
                        sp.part_gen,
                        &mut cur_pos,
                        kept.as_mut_ptr(),
                        output,
                        eb,
                    )
                })?;
                if !ok {
                    break;
                }

                let kp = kept.as_mut_ptr();
                kp.add(OFF_REC_SRC_DV_GEN).cast::<u64>().write(sp.dv_gen);
                kp.add(OFF_REC_SRC_NDEAD).cast::<u32>().write(0);
                let fp = kp.add(OFF_REC_FLAGS).cast::<u32>();
                fp.write(SIFT_DERIVED_UNSETTLED_DV | (fp.read() & !SIFT_DERIVED_GLOBAL_MEMBER));

                host_result!(sift_r3_derived_append_carried_try(build, kept.as_ptr()))?;
                if !by_granule {
                    break;
                }
            }
            {
                sift_derived_progress_carried(build.cast(), sp.nrows);
                let rp = build.byte_add(OFF_BUILD_REUSED_BATCHES).cast::<u64>();
                rp.write(rp.read().wrapping_add(1));
            }
            #[cfg(feature = "testing")]
            {
                sift_preagg_refresh_stats.summary_granules_reused += i64::from(sp.ngranules);
            }
            return Ok(());
        }
        if disp == SIFT_DPART_CLEAN_CARRY || disp == SIFT_DPART_DEFERRED_CARRY {
            let mut local_pos: c_int = 0;
            let pos_ptr = if !pos.is_null() {
                pos
            } else {
                sift_pg_base::host_result!(sift_r3_derived_lower_try(
                    previous,
                    sp.part_gen,
                    &mut local_pos
                ))?;
                &mut local_pos
            };
            if disp == SIFT_DPART_CLEAN_CARRY {
                {
                    let rp = build.byte_add(OFF_BUILD_REUSED_BATCHES).cast::<u64>();
                    rp.write(rp.read().wrapping_add(1));
                }
                #[cfg(feature = "testing")]
                {
                    let kind = ops.byte_add(OFF_OPS_KIND).cast::<c_int>().read();
                    if kind == SIFT_AM_PREAGG {
                        sift_preagg_refresh_stats.summary_granules_reused +=
                            i64::from(sp.ngranules);
                    }
                }
            }

            sift_pg_base::host_result!(sift_r3_derived_carry_records_try(
                previous, s, pos_ptr, build
            ))?;
            return Ok(());
        }
        if disp == SIFT_DPART_DEFERRED_PENDING && !previous.is_null() {
            let (has_merge, prev_n) = (
                !ops.byte_add(OFF_OPS_MERGE_PART)
                    .cast::<*const c_void>()
                    .read()
                    .is_null(),
                previous.byte_add(OFF_LEDGER_N).cast::<c_int>().read(),
            );
            if has_merge && prev_n > 0 {
                let budget = build.byte_add(OFF_BUILD_BUDGET).cast::<u64>().read();

                sift_pg_base::host_result!(sift_r3_derived_spool_write_try(
                    pending,
                    budget / 16,
                    s,
                    SIZEOF_SPART
                ))?;
            }
        }
        let _ = SIFT_AM_PREAGG;
        Ok(())
    }
}
