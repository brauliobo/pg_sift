//! Format 2 key-check parallel dispatch and two-tier bitmap heap check.

use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;

use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_f2_part::f2_check::HeapTidTracker;
use sift_host::SiftError;

use crate::f2::storage::abi::base::pg_free;
use crate::f2::storage::abi::structs::CSiftPartDesc;
use crate::f2::storage::common::{
    err_from_buf, pg_alloc_cur, pg_mcxt_reset, pg_rs_call, pg_rs_call_out,
};
use crate::f2::storage::root::entry::{sift_rs_f2_check_l0, sift_rs_f2_check_objects};
use crate::f2::storage::root::pg_prims::{
    mf_read_parts, mf_read_range, sift_f2_pg_check_interrupts_try,
};
use crate::guard::{opt_slice, run_ffi};
use crate::host::{sift_mem_budget_bytes, sift_mem_trim_os};

use super::*;

unsafe fn run_key_units_impl(
    rel: *mut HostRel,
    units: &[KeyCheckUnit],
    next: &AtomicU32,
) -> Result<KeyCheckCounts, SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let mut eb = SiftErrBuf::zeroed();
        let mut spec_ptr = ptr::null();
        let st = sift_f2s3_chk_store_info_try(rel, &mut spec_ptr, ptr::null_mut(), &mut eb);
        if st != SiftStatus::Ok {
            return Err(err_from_buf(st, &eb));
        }
        let part_cx = create_mcxt(c"sift f2 check part")?;
        let mut counts = KeyCheckCounts::default();
        let nunits = units.len() as u32;
        loop {
            let i = next.fetch_add(1, Ordering::Relaxed);
            if i >= nunits {
                break;
            }
            let u = &units[i as usize];
            let old = sift_f2s3_chk_mcxt_switch(part_cx.0.cast());
            let ures = (|| -> Result<(), SiftError> {
                let st = sift_f2_pg_check_interrupts_try(&mut eb);
                if st != SiftStatus::Ok {
                    return Err(err_from_buf(st, &eb));
                }
                if u.l0 {
                    let st =
                        sift_rs_f2_check_l0(rel, spec_ptr, (&raw const u.entry).cast(), &mut eb);
                    if st != SiftStatus::Ok {
                        return Err(err_from_buf(st, &eb));
                    }
                } else {
                    check_part_impl(
                        rel,
                        &*spec_ptr,
                        &u.entry,
                        &u.desc,
                        &mut counts.granules,
                        &mut counts.rows,
                    )?;

                    counts.parts += 1;
                }
                Ok(())
            })();

            sift_f2s3_chk_mcxt_switch(old);
            pg_mcxt_reset(part_cx.0.cast());

            ures?;
        }
        Ok(counts)
    }
}

/// Parallel worker entrypoint called from `sift_f2_check_keys_worker` and leader.
///
/// # Safety
/// `units` holds `nunits` `KeyCheckUnit`s; `next_atomic` is a PG `pg_atomic_uint32`;
/// `counts_out` is a writable `KeyCheckCounts`.
pub unsafe extern "C" fn sift_f2s3_chk_run_units_rs(
    rel: *mut HostRel,
    units: *const c_void,
    nunits: u32,
    next_atomic: *mut c_void,
    counts_out: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let _f = || {
            let (sl, next) = (
                opt_slice(units.cast::<KeyCheckUnit>(), nunits as usize),
                &*next_atomic.cast::<AtomicU32>(),
            );
            let c = run_key_units_impl(rel, sl, next)?;
            *counts_out.cast::<KeyCheckCounts>() = c;
            Ok(())
        };
        crate::guard::run_ffi(err, _f)
    }
}

unsafe fn check_key_batch(
    rel: *mut HostRel,
    units: &[KeyCheckUnit],
    parallel: bool,
    max_workers: c_int,
    batch_cx: *mut sift_abi::HostMemCtx,
    counts: &mut KeyCheckCounts,
) -> Result<(), SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        if units.is_empty() {
            return Ok(());
        }
        let old = sift_f2s3_chk_mcxt_switch(batch_cx);
        let res = (|| -> Result<(), SiftError> {
            let mut ran = false;
            if parallel && units.len() > 1 && max_workers > 0 {
                let nworkers = max_workers.min((units.len() - 1) as c_int);
                let mut eb = SiftErrBuf::zeroed();
                let st = sift_f2s3_chk_par_run_try(
                    rel,
                    units.as_ptr().cast(),
                    units.len() as u32,
                    size_of::<KeyCheckUnit>(),
                    nworkers,
                    core::ptr::from_mut(counts).cast(),
                    &mut ran,
                    &mut eb,
                );
                if st != SiftStatus::Ok {
                    return Err(err_from_buf(st, &eb));
                }
            }
            if !ran {
                let next = AtomicU32::new(0);
                let batch = run_key_units_impl(rel, units, &next)?;
                counts.parts += batch.parts;
                counts.granules += batch.granules;
                counts.rows += batch.rows;
            }
            Ok(())
        })();

        sift_f2s3_chk_mcxt_switch(old);
        pg_mcxt_reset(batch_cx);

        res
    }
}

unsafe fn check_keys_impl(rel: *mut HostRel) -> Result<*mut c_char, SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let mr = mf_read_range(rel, ptr::null(), ptr::null())?;
        let mut max_workers: c_int = 0;
        let mut parallel = false;
        let mut lim_units = 0u32;
        sift_f2s3_chk_par_env(rel, &mut max_workers, &mut parallel, &mut lim_units);
        let budget = sift_mem_budget_bytes(SIFT_BUDGET_MAINT_MEM, 1, 4);
        let mem_lim = budget / (2 * size_of::<KeyCheckUnit>());
        let limit = (lim_units as usize).min(mem_lim).max(1);

        let nmr = usize::try_from(mr.n).unwrap_or(0);
        let entries = opt_slice(mr.entries, nmr);
        let mut planned = nmr as u64;
        for ent in entries {
            planned += u64::from(ent.nparts);
        }
        let cap = (planned as usize).min(limit).max(1);
        let batch_cx = create_mcxt(c"sift f2 check work batch")?;
        let mut units: Vec<KeyCheckUnit> = Vec::with_capacity(cap);
        let mut counts = KeyCheckCounts::default();

        let run_res = (|| -> Result<(), SiftError> {
            for ent in entries {
                let (parts_ptr, np) = mf_read_parts(rel, ent)?;
                let npu = usize::try_from(np).unwrap_or(0);
                let pres = (|| -> Result<(), SiftError> {
                    for p in 0..=npu {
                        let is_l0 = p == npu;
                        let desc = if is_l0 {
                            zeroed()
                        } else {
                            *parts_ptr.cast::<CSiftPartDesc>().add(p)
                        };
                        units.push(KeyCheckUnit {
                            entry: *ent,
                            desc,
                            l0: is_l0,
                        });
                        if units.len() == cap {
                            check_key_batch(
                                rel,
                                &units,
                                parallel,
                                max_workers,
                                batch_cx.0.cast(),
                                &mut counts,
                            )?;

                            units.clear();
                        }
                    }
                    Ok(())
                })();
                if !parts_ptr.is_null() {
                    pg_free(parts_ptr);
                }
                pres?;
            }

            check_key_batch(
                rel,
                &units,
                parallel,
                max_workers,
                batch_cx.0.cast(),
                &mut counts,
            )?;
            Ok(())
        })();

        drop(batch_cx);
        drop(units);
        if !mr.entries.is_null() {
            pg_free(mr.entries);
        }
        run_res?;

        let mut eb = SiftErrBuf::zeroed();
        let st = sift_rs_f2_check_objects(rel, &mut eb);
        if st != SiftStatus::Ok {
            return Err(err_from_buf(st, &eb));
        }
        sift_mem_trim_os();

        let text = format!(
            "parts={} granules={} rows={} exact\0",
            counts.parts, counts.granules, counts.rows
        );
        let out = pg_alloc_cur(text.len(), false)?;
        sift_pg_base::guard::write_slice(out, text.as_ref());
        Ok(out.cast::<c_char>())
    }
}

/// # Safety
/// `rel` must be a valid open PostgreSQL `Relation`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_check_keys(rel: *mut HostRel) -> *mut c_char {
    // SAFETY: `pg_rs_call_out` drops all Rust locals before any PG error raise.
    unsafe {
        pg_rs_call_out(rel, ptr::null_mut(), |out, eb| {
            run_ffi(eb, || {
                *out = check_keys_impl(rel)?;
                Ok(())
            })
        })
    }
}

/* ---- Heap TID check (preserves HeapTidTracker two-tier bitmap + sift_mem_trim_os) ---- */

/// # Safety
/// `tracker` is a live `&mut HeapTidTracker`; `tids` holds `n` entries; `live` holds `ceil(n/64)`.
pub unsafe extern "C" fn sift_f2s3_chk_heap_mark_rs(
    tracker: *mut c_void,
    tids: *const u64,
    live: *const u64,
    n: c_int,
) {
    sift_pg_base::ffi_catch_or!((), {
        let len = usize::try_from(n).unwrap_or(0);
        let words = len.div_ceil(64);
        // SAFETY: caller provides live tracker and valid slices.
        let (tr, ts, lb) = unsafe {
            (
                &mut *tracker.cast::<HeapTidTracker>(),
                opt_slice(tids, len),
                opt_slice(live, words),
            )
        };
        tr.mark_live_batch(ts, lb);
    });
}

/// # Safety
/// `tracker` is a live `&mut HeapTidTracker`.
pub unsafe extern "C" fn sift_f2s3_chk_heap_tid_step_rs(tracker: *mut c_void, tid: u64) -> u8 {
    let mut act = 0u8;
    sift_pg_base::ffi_catch_or!((), {
        // SAFETY: `tracker` is live.
        act = unsafe { (*tracker.cast::<HeapTidTracker>()).check_heap_tid(tid) } as u8;
    });
    act
}

/// # Safety
/// `tracker` is live; `tids_out` and `n_out` are writable.
pub unsafe extern "C" fn sift_f2s3_chk_heap_recheck_slice_rs(
    tracker: *mut c_void,
    tids_out: *mut *const u64,
    n_out: *mut c_int,
) {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        sift_pg_base::ffi_catch_or!((), {
            let sl = (*tracker.cast::<HeapTidTracker>()).sort_recheck();

            *tids_out = sl.as_ptr();
            *n_out = sl.len() as c_int;
        });
    }
}

/// # Safety
/// `tracker` is a live `&mut HeapTidTracker`.
pub unsafe extern "C" fn sift_f2s3_chk_heap_recheck_clear_rs(tracker: *mut c_void) {
    sift_pg_base::ffi_catch_or!((), {
        // SAFETY: `tracker` is live.
        unsafe { (*tracker.cast::<HeapTidTracker>()).clear_recheck() };
    });
}

unsafe fn check_heap_impl(index: *mut HostRel) -> Result<(), SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let mut eb = SiftErrBuf::zeroed();
        let mut heap = ptr::null_mut();
        let mut snap = ptr::null_mut();
        let mut cap = 0i64;
        let mut moves = ptr::null_mut();
        let st =
            sift_f2s3_chk_heap_open_try(index, &mut heap, &mut snap, &mut cap, &mut moves, &mut eb);
        if st != SiftStatus::Ok {
            return Err(err_from_buf(st, &eb));
        }
        let _close = HeapCloseGuard {
            heap: heap.cast(),
            snap,
            moves,
        };
        let recheck_cap = (cap / 8 + 1).min(HEAP_RECHECK_BATCH).max(1) as usize;
        let mut tracker = HeapTidTracker::new(cap.max(1) as usize, recheck_cap);
        let tr_ptr = (&raw mut tracker).cast::<c_void>();

        let st = sift_f2s3_chk_index_scan_try(heap.cast(), index, snap, tr_ptr, &mut eb);
        if st != SiftStatus::Ok {
            return Err(err_from_buf(st, &eb));
        }
        sift_mem_trim_os();
        tracker.finish_index_pass();
        sift_f2s3_chk_test_bump(1, 1);

        let st =
            sift_f2s3_chk_heap_range_scan_try(heap.cast(), index, snap, tr_ptr, moves, &mut eb);
        if st != SiftStatus::Ok {
            return Err(err_from_buf(st, &eb));
        }
        sift_f2s3_chk_test_bump(2, 1);
        Ok(())
    }
}

/// # Safety
/// `index` must be a valid open PostgreSQL index `Relation`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_check_heap(index: *mut HostRel) {
    // SAFETY: `pg_rs_call` drops all Rust locals (including `HeapCloseGuard` + `HeapTidTracker`)
    // before any PG error raise.
    unsafe { pg_rs_call(index, |eb| run_ffi(eb, || check_heap_impl(index))) };
}

#[repr(C)]
#[derive(Debug)]
pub struct SiftFnTbl22C([*const core::ffi::c_void; 5]);
unsafe impl Sync for SiftFnTbl22C {}

#[unsafe(no_mangle)]
pub static sift_fn_tbl_22_heap: SiftFnTbl22C = SiftFnTbl22C([
    sift_f2s3_chk_run_units_rs as *const core::ffi::c_void,
    sift_f2s3_chk_heap_mark_rs as *const core::ffi::c_void,
    sift_f2s3_chk_heap_tid_step_rs as *const core::ffi::c_void,
    sift_f2s3_chk_heap_recheck_slice_rs as *const core::ffi::c_void,
    sift_f2s3_chk_heap_recheck_clear_rs as *const core::ffi::c_void,
]);
