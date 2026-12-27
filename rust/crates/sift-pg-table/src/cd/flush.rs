//! Live C-ABI cutover for `src/table/f2/col_delta/flush.c`.

use core::ffi::{c_int, c_void};
use core::ptr;
use core::sync::atomic::{AtomicU64, Ordering};
use sift_pg_base::pg::externs::sift_r3_host_rel_name;

use sift_abi::{HostRel, HostTransactionStage, SiftErrBuf, SiftStatus};

use crate::common::{TABLE_ERR_SERIALIZATION_FAILURE, cstr_str, err_from_buf, raise_pg_err};

const SIFT_COL_DELTA_REGROUPS: c_int = 8;

static REENCODES: AtomicU64 = AtomicU64::new(0);
static PARTLIST_READS: AtomicU64 = AtomicU64::new(0);

use crate::pg_leaf::cd_maint::{
    cd_is_serializable, cdf_compact_stage_try, cdf_conflict_in_try,
    cdf_flush_part_try as sift_r3_cdf_flush_part_try, cdf_item_part_id, cdf_stage_event_try,
};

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
    {
        // SAFETY: groups staged items by partition directly in Rust.
        unsafe {
            crate::cd::maint::sift_rs_cdf_stage_by_part_blocks(
                cd.cast(),
                pressure,
                cd_is_serializable(),
                ord,
                nlive,
                pages,
                npages,
            )
        }
    }
}

/// Entrypoint for `flush_stage` loop orchestration.
///
/// # Safety
/// All pointers must be valid.
pub unsafe fn sift_rs_col_delta_flush_stage_loop(
    rel: *mut HostRel,
    store: *mut crate::types::CSiftF2Store,
    st_ptr: *mut HostTransactionStage,
    cd: *mut c_void,
    pressure: bool,
    next: u64,
) -> Result<(), sift_host::SiftError> {
    let mut eb = SiftErrBuf::zeroed();
    let mut ord = ptr::null_mut();
    let mut nlive: c_int = 0;
    let mut pages = ptr::null_mut();
    let mut npages: c_int = 0;
    // SAFETY: `cd` is a valid stage pointer.
    unsafe { regroup_stage_blocks(cd, pressure, &mut ord, &mut nlive, &mut pages, &mut npages)? };
    let mut regroups = 0;
    let mut lo = 0;
    while lo < nlive {
        sift_pg_base::pg::check_interrupts()?;
        // SAFETY: reads `part_id` of `ord[lo]`.
        let part_id = unsafe { cdf_item_part_id(cd, ord, lo) };
        let mut hi = lo;
        while hi < nlive {
            // SAFETY: reads `part_id` of `ord[hi]`.
            if unsafe { cdf_item_part_id(cd, ord, hi) } != part_id {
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
                TABLE_ERR_SERIALIZATION_FAILURE,
                &format!(
                    "sift: the partitions of \"{name}\" were merged {regroups} times while a transaction flushed its column deltas"
                ),
                None,
                None,
            ));
        }
        unsafe { cdf_conflict_in_try(rel, pages, npages) }?;
        // SAFETY: frees old `ord` before re-grouping.
        unsafe { crate::c_host::sift_host_free(ord) };
        ord = ptr::null_mut();
        // SAFETY: `cd` is a valid stage pointer.
        unsafe {
            regroup_stage_blocks(cd, pressure, &mut ord, &mut nlive, &mut pages, &mut npages)?
        };
        lo = 0;
    }
    unsafe { cdf_compact_stage_try(cd, pressure) }?;
    unsafe { cdf_conflict_in_try(rel, pages, npages) }?;
    Ok(())
}

/// Entrypoint for `sift_col_delta_stage_event`.
///
/// # Safety
/// All pointers must be valid.
pub unsafe extern "C" fn sift_rs_col_delta_stage_event(
    rel: *mut HostRel,
    st_ptr: *mut HostTransactionStage,
    ev: c_int,
    sub: u32,
    parent: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: dispatches stage event inside `SIFT_HOST_TRY`.
    unsafe { crate::guard::run_ffi(err, || cdf_stage_event_try(rel, st_ptr, ev, sub, parent)) }
}
