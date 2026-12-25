//! Live C-ABI cutover for `src/table/f2/col_delta/flush.c`.

use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use core::sync::atomic::{AtomicU64, Ordering};

use sift_abi::{SiftErrBuf, SiftStatus};

use crate::c_host::sift_host_check_interrupts;
use crate::ffi_guard;
use crate::r3_tbl2_ffi::R3_ERR_SERIALIZATION;
use crate::r3_tbl2_ffi::{cstr_str, err_from_buf, raise_pg_err};

const SIFT_COL_DELTA_REGROUPS: c_int = 8;

static REENCODES: AtomicU64 = AtomicU64::new(0);
static PARTLIST_READS: AtomicU64 = AtomicU64::new(0);

use crate::r3_tbl2_ffi::pg_leaf::cd_maint::{
    cd_is_serializable as sift_pg_cd_is_serializable,
    cdf_compact_stage_try as sift_r3_cdf_compact_stage_try,
    cdf_conflict_in_try as sift_r3_cdf_conflict_in_try,
    cdf_flush_part_try as sift_r3_cdf_flush_part_try, cdf_item_part_id as sift_r3_cdf_item_part_id,
    cdf_stage_event_try as sift_r3_cdf_stage_event_try,
};

unsafe extern "C" {
    fn sift_r3_host_rel_name(rel: *mut c_void) -> *const c_char;
}

/// Returns and resets `sift_col_delta_reencodes` testing counter.
#[unsafe(no_mangle)]
pub extern "C" fn sift_rs_test_cd_reencodes() -> i64 {
    REENCODES.swap(0, Ordering::Relaxed) as i64
}

/// Returns and resets `sift_col_delta_partlist_reads` testing counter.
#[unsafe(no_mangle)]
pub extern "C" fn sift_rs_test_cd_partlist_reads() -> i64 {
    PARTLIST_READS.swap(0, Ordering::Relaxed) as i64
}

unsafe fn regroup_stage_blocks(
    cd: *mut c_void,
    pressure: bool,
    ord: &mut *mut c_int,
    nlive: &mut c_int,
    pages: &mut *mut u32,
    npages: &mut c_int,
) -> Result<(), sift_host::SiftError> {
    crate::guard::host_try(|eb| {
        // SAFETY: groups staged items by partition directly in Rust.
        unsafe {
            crate::flip4_table_f2::cd_maint_ffi::sift_rs_cdf_stage_by_part_blocks(
                cd.cast(),
                pressure,
                sift_pg_cd_is_serializable(),
                ord,
                nlive,
                pages,
                npages,
                eb,
            )
        }
    })
}

/// Entrypoint for `flush_stage` loop orchestration.
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_col_delta_flush_stage_loop(
    rel: *mut c_void,
    store: *mut c_void,
    st_ptr: *mut c_void,
    cd: *mut c_void,
    pressure: bool,
    next: u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let mut eb = SiftErrBuf::zeroed();
        let mut ord: *mut c_int = ptr::null_mut();
        let mut nlive: c_int = 0;
        let mut pages: *mut u32 = ptr::null_mut();
        let mut npages: c_int = 0;
        // SAFETY: `cd` is a valid stage pointer.
        unsafe {
            regroup_stage_blocks(cd, pressure, &mut ord, &mut nlive, &mut pages, &mut npages)?
        };
        let mut regroups = 0;
        let mut lo = 0;
        while lo < nlive {
            crate::guard::host_try(|eb| {
                // SAFETY: checks interrupts inside `SIFT_HOST_TRY`.
                unsafe { sift_host_check_interrupts(eb) }
            })?;
            // SAFETY: reads `part_id` of `ord[lo]`.
            let part_id = unsafe { sift_r3_cdf_item_part_id(cd, ord, lo) };
            let mut hi = lo;
            while hi < nlive {
                // SAFETY: reads `part_id` of `ord[hi]`.
                if unsafe { sift_r3_cdf_item_part_id(cd, ord, hi) } != part_id {
                    break;
                }
                hi += 1;
            }
            let mut moved = 0;
            let mut reenc = 0u64;
            let mut preads = 0u64;
            // SAFETY: flushes one partition run inside `SIFT_HOST_TRY`.
            let st = unsafe {
                sift_r3_cdf_flush_part_try(
                    rel,
                    store,
                    st_ptr,
                    cd,
                    ord,
                    lo,
                    hi,
                    next,
                    &mut moved,
                    &mut reenc,
                    &mut preads,
                    &mut eb,
                )
            };
            REENCODES.fetch_add(reenc, Ordering::Relaxed);
            PARTLIST_READS.fetch_add(preads, Ordering::Relaxed);
            if st != SiftStatus::Ok {
                return Err(err_from_buf(st, &eb));
            }
            if moved == 0 {
                lo = hi;
                continue;
            }
            regroups += 1;
            if regroups > SIFT_COL_DELTA_REGROUPS {
                // SAFETY: reads relation name.
                let name = unsafe { cstr_str(sift_r3_host_rel_name(rel)) };
                return Err(raise_pg_err(
                    R3_ERR_SERIALIZATION,
                    &format!(
                        "sift: the partitions of \"{name}\" were merged {regroups} times while a transaction flushed its column deltas"
                    ),
                    None,
                    None,
                ));
            }
            crate::guard::host_try(|eb| {
                // SAFETY: records SSI conflict on affected pages inside `SIFT_HOST_TRY`.
                unsafe { sift_r3_cdf_conflict_in_try(rel, pages, npages, eb) }
            })?;
            // SAFETY: frees old `ord` before re-grouping.
            unsafe { crate::c_host::sift_host_free(ord.cast()) };
            ord = ptr::null_mut();
            // SAFETY: `cd` is a valid stage pointer.
            unsafe {
                regroup_stage_blocks(cd, pressure, &mut ord, &mut nlive, &mut pages, &mut npages)?
            };
            lo = 0;
        }
        crate::guard::host_try(|eb| {
            // SAFETY: compacts stage and records SSI conflict inside `SIFT_HOST_TRY`.
            unsafe { sift_r3_cdf_compact_stage_try(cd, pressure, eb) }
        })?;
        crate::guard::host_try(|eb| {
            // SAFETY: records SSI conflict on final pages inside `SIFT_HOST_TRY`.
            unsafe { sift_r3_cdf_conflict_in_try(rel, pages, npages, eb) }
        })?;
        Ok(())
    })
}

/// Entrypoint for `sift_col_delta_stage_event`.
///
/// # Safety
/// All pointers must be valid.
pub unsafe extern "C" fn sift_rs_col_delta_stage_event(
    rel: *mut c_void,
    st_ptr: *mut c_void,
    ev: c_int,
    sub: u32,
    parent: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: dispatches stage event inside `SIFT_HOST_TRY`.
    unsafe {
        crate::guard::run_host_try(err, |eb| {
            sift_r3_cdf_stage_event_try(rel, st_ptr, ev, sub, parent, eb)
        })
    }
}
