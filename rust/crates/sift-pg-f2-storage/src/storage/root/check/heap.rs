use super::*;
use crate::f2::consts::SIFT_SCOPE_READY;
use crate::f2::manifest::core_f2_wrap::{sift_f2_pg_rel_is_derived, sift_f2_pg_rel_is_index};
use crate::f2::storage::common::{pg_alloc_cur, pg_mcxt_reset, pg_rs_call, pg_rs_call_out};
use crate::f2::storage::root::dml::track::track_readiness;
use crate::f2::storage::root::entry::sift_rs_f2_check_objects;
use crate::f2::storage::root::pg_prims::{mf_read_parts, mf_read_range, sift_f2_pg_check_interrupts_try};
use crate::guard::{opt_slice, run_ffi};
use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ops::ControlFlow;
use core::ptr;
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_f2_part::f2_check::HeapTidTracker;
use sift_host::SiftError;
use sift_pg_base::pg::{Pg, TableRow, TableRows};
use sift_pg_base::zero::FromZeros;
unsafe fn run_key_units_impl(
    rel: &HostRel,
    units: &[KeyCheckUnit],
    next: &AtomicU32,
) -> Result<KeyCheckCounts, SiftError> {
    unsafe {
        let mut spec_ptr = ptr::null();
        sift_pg_base::host_result!(sift_f2s3_chk_store_info_try(rel.as_ptr(), &mut spec_ptr, ptr::null_mut()))?;
        let part_cx = create_mcxt(c"sift f2 check part")?;
        let (mut counts, nunits) = (KeyCheckCounts::default(), units.len() as u32);
        loop {
            let i = next.fetch_add(1, Ordering::Relaxed);
            if i >= nunits {
                break;
            }
            let u = &units[i as usize];
            let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(part_cx.0.cast());
            let ures = (|| -> Result<(), SiftError> {
                sift_pg_base::host_result!(sift_f2_pg_check_interrupts_try())?;
                if u.l0 {
                    crate::storage::build::pruning_hooks::sift_f2d_check_l0_try(
                        rel,
                        spec_ptr,
                        (&raw const u.entry).cast(),
                    )?;
                } else {
                    check_part_impl(rel, &*spec_ptr, &u.entry, &u.desc, &mut counts.granules, &mut counts.rows)?;
                    counts.parts += 1;
                }
                Ok(())
            })();
            drop(_mcxt);
            pg_mcxt_reset(part_cx.0.cast());
            ures?;
        }
        Ok(counts)
    }
}
pub unsafe extern "C" fn sift_f2s3_chk_run_units_rs(
    rel: *mut HostRel,
    units: *const c_void,
    nunits: u32,
    next_atomic: *mut c_void,
    counts_out: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let _f = || {
            let (sl, next) = (
                {
                    let ptr: *const KeyCheckUnit = units.cast();
                    opt_slice(ptr, nunits as usize)
                },
                &*next_atomic.cast::<AtomicU32>(),
            );
            let c = run_key_units_impl(&*rel, sl, next)?;
            *counts_out.cast::<KeyCheckCounts>() = c;
            Ok(())
        };
        crate::guard::run_ffi(err, _f)
    }
}
unsafe fn check_key_batch(
    rel: &HostRel,
    units: &[KeyCheckUnit],
    parallel: bool,
    max_workers: c_int,
    batch_cx: &sift_abi::HostMemCtx,
    counts: &mut KeyCheckCounts,
) -> Result<(), SiftError> {
    unsafe {
        if units.is_empty() {
            return Ok(());
        }
        let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(batch_cx.as_ptr());
        let res = (|| -> Result<(), SiftError> {
            let mut ran = false;
            if parallel && units.len() > 1 && max_workers > 0 {
                let nworkers = max_workers.min((units.len() - 1) as i32);
                sift_pg_base::host_result!(sift_f2s3_chk_par_run_try(
                    rel.as_ptr(),
                    units.as_ptr().cast(),
                    units.len() as u32,
                    size_of::<KeyCheckUnit>(),
                    nworkers,
                    core::ptr::from_mut(counts).cast(),
                    &mut ran
                ))?;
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
        drop(_mcxt);
        pg_mcxt_reset(batch_cx.as_ptr());
        res
    }
}
unsafe fn check_keys_impl(rel: &HostRel) -> Result<String, SiftError> {
    unsafe {
        let mr = mf_read_range(rel, None, None)?;
        let mut max_workers: c_int = 0;
        let (mut parallel, mut lim_units) = (false, 0u32);
        sift_f2s3_chk_par_env(rel.as_ptr(), &mut max_workers, &mut parallel, &mut lim_units);
        let budget = (crate::host::bindings().crt.sift_mem_budget_bytes)(SIFT_BUDGET_MAINT_MEM, 1, 4);
        let mem_lim = budget / (2 * size_of::<KeyCheckUnit>());
        let limit = (lim_units as usize).min(mem_lim).max(1);
        let mut planned = mr.len() as u64;
        for ent in mr.iter() {
            planned += u64::from(ent.nparts);
        }
        let cap = (planned as usize).min(limit).max(1);
        let batch_cx = create_mcxt(c"sift f2 check work batch")?;
        let mut units: Vec<KeyCheckUnit> = Vec::with_capacity(cap);
        let mut counts = KeyCheckCounts::default();
        let run_res = (|| -> Result<(), SiftError> {
            for ent in mr.iter() {
                let parts = mf_read_parts(rel, ent)?;
                for p in 0..=parts.len() {
                    let (desc, l0) = parts.get(p).map_or_else(|| (FromZeros::new_zeroed(), true), |d| (*d, false));
                    units.push(KeyCheckUnit { entry: *ent, desc, l0 });
                    if units.len() == cap {
                        check_key_batch(rel, &units, parallel, max_workers, &*batch_cx.0.cast(), &mut counts)?;
                        units.clear();
                    }
                }
            }
            check_key_batch(rel, &units, parallel, max_workers, &*batch_cx.0.cast(), &mut counts)?;
            Ok(())
        })();
        drop(batch_cx);
        drop(units);
        run_res?;
        sift_rs_f2_check_objects(rel)?;
        if !sift_f2_pg_rel_is_index(rel) && !sift_f2_pg_rel_is_derived(rel) {
            check_addresses(&*rel)?;
        }
        (crate::host::bindings().crt.sift_mem_trim_os)();
        Ok(format!("parts={} granules={} rows={} exact\0", counts.parts, counts.granules, counts.rows))
    }
}
pub unsafe extern "C" fn sift_f2_check_keys(rel: *mut HostRel) -> *mut c_char {
    unsafe {
        pg_rs_call_out(rel, ptr::null_mut(), |out, eb| {
            run_ffi(eb, || {
                let text = check_keys_impl(&*rel)?;
                let copy = pg_alloc_cur(text.len(), false)?;
                sift_pg_base::guard::write_slice(copy, text.as_ref());
                *out = copy.cast::<c_char>();
                Ok(())
            })
        })
    }
}
/* ---- Heap TID check (preserves HeapTidTracker two-tier bitmap + sift_mem_trim_os) ---- */
struct HeapCheckState {
    tracker: HeapTidTracker,
    snap_xmin: u64,
}
pub unsafe extern "C" fn sift_f2s3_chk_heap_mark_rs(
    tracker: *mut c_void,
    part: *const crate::f2::storage::abi::base::CPartDesc,
    tids: *const u64,
    live: *const u64,
    n: c_int,
) {
    sift_pg_base::ffi_catch_keep!((), {
        let len = usize::try_from(n).unwrap_or(0);
        let words = len.div_ceil(64);
        let (st, part, ts, lb) = unsafe {
            (&mut *tracker.cast::<HeapCheckState>(), part.as_ref(), opt_slice(tids, len), opt_slice(live, words))
        };
        let settled = part.is_some_and(|d| crate::storage::part::vis::sift_vis_part_inserts_settled(d, st.snap_xmin));
        st.tracker.mark_live_batch(ts, lb, settled);
    });
}
pub unsafe extern "C" fn sift_f2s3_chk_heap_tid_step_rs(tracker: *mut c_void, tid: u64) -> u8 {
    let mut act = 0u8;
    sift_pg_base::ffi_catch_keep!((), {
        act = unsafe { (*tracker.cast::<HeapCheckState>()).tracker.check_heap_tid(tid) } as u8;
    });
    act
}
pub unsafe extern "C" fn sift_f2s3_chk_heap_recheck_slice_rs(
    tracker: *mut c_void,
    tids_out: *mut *const u64,
    n_out: *mut c_int,
) {
    unsafe {
        sift_pg_base::ffi_catch_keep!((), {
            let sl = (*tracker.cast::<HeapCheckState>()).tracker.sort_recheck();
            *tids_out = sl.as_ptr();
            *n_out = sl.len() as i32;
        });
    }
}
pub unsafe extern "C" fn sift_f2s3_chk_heap_recheck_clear_rs(tracker: *mut c_void) {
    sift_pg_base::ffi_catch_keep!((), {
        unsafe { (*tracker.cast::<HeapCheckState>()).tracker.clear_recheck() };
    });
}
fn expect_stored_once(tracker: &HeapTidTracker) -> Result<(), SiftError> {
    tracker.stored_twice().map_or(Ok(()), |tid| {
        let (block, offset) = (tid >> 16, tid & 0xFFFF);
        Err(corrupt_err(format!("The row at address ({block},{offset}) is stored more than once.")))
    })
}
/// Whether the rows at an address differ in a column that both have: a copy of a row can lack its large values.
fn holds_different_rows(rows: TableRows<'_>, tid: u64) -> Result<bool, SiftError> {
    let (mut known, mut differ) = (Vec::<Option<u64>>::new(), false);
    let compare = |token: Pg<'_>, row: TableRow<'_>| {
        if row.tid() != tid {
            return ControlFlow::Continue(());
        }
        for (at, value) in row.values(token).enumerate() {
            let hash = value.map(|value| value.hash(token));
            match known.get_mut(at) {
                None => known.push(hash),
                Some(seen) => {
                    differ |= seen.zip(hash).is_some_and(|(seen, hash)| seen != hash);
                    *seen = seen.or(hash);
                }
            }
        }
        if differ { ControlFlow::Break(()) } else { ControlFlow::Continue(()) }
    };
    // SAFETY: `compare` owns nothing.
    unsafe { rows.scan(None, compare) }?;
    Ok(differ)
}
/// Reads the addresses of the rows as often as memory asks for, and takes each of them once.
unsafe fn check_addresses(table: &HostRel) -> Result<(), SiftError> {
    let budget =
        (crate::host::bindings().crt.sift_mem_budget_bytes)(SIFT_BUDGET_MAINT_MEM, 1, 2).clamp(64 * 1024, 256 << 20);
    let mut tracker = HeapTidTracker::new(budget / size_of::<u64>(), 1);
    loop {
        let note = |_: Pg<'_>, row: TableRow<'_>| {
            tracker.mark_live(row.tid());
            ControlFlow::Continue(())
        };
        // SAFETY: the caller has the table open and locked, a snapshot is active, and `note` owns nothing.
        let rows = unsafe {
            let rows = TableRows::new(table.as_ptr().cast(), ptr::null_mut());
            rows.scan(None, note)?;
            rows
        };
        if let Some(tid) = tracker.stored_twice()
            && holds_different_rows(rows, tid)?
        {
            let (block, offset) = (tid >> 16, tid & 0xFFFF);
            return Err(corrupt_err(format!(
                "Address ({block},{offset}) holds different rows: VACUUM FULL gives each of them its own."
            )));
        }
        expect_stored_once(&tracker)?;
        if !tracker.next_pass() {
            return Ok(());
        }
    }
}
unsafe fn check_heap_impl(index: &HostRel) -> Result<(), SiftError> {
    unsafe {
        let (mut heap, mut snap, mut cap) = (ptr::null_mut(), ptr::null_mut(), 0i64);
        let mut moves = ptr::null_mut();
        sift_pg_base::host_result!(sift_f2s3_chk_heap_open_try(
            index.as_ptr(),
            &mut heap,
            &mut snap,
            &mut cap,
            &mut moves
        ))?;
        let _close = HeapCloseGuard { heap: heap.cast(), snap, moves: moves.cast() };
        let recheck_cap = (cap / 8 + 1).min(HEAP_RECHECK_BATCH).max(1) as usize;
        let mut state = HeapCheckState {
            tracker: HeapTidTracker::new(cap.max(1) as usize, recheck_cap),
            snap_xmin: crate::storage::part::vis::sift_vis_snap_xmin(snap),
        };
        let scan_index = |state: &mut HeapCheckState| -> Result<(), SiftError> {
            let noted = ptr::from_mut(state).cast();
            sift_pg_base::host_result!(sift_f2s3_chk_index_scan_try(heap.cast(), index.as_ptr(), snap, noted))?;
            expect_stored_once(&state.tracker)
        };
        scan_index(&mut state)?;
        (crate::host::bindings().crt.sift_mem_trim_os)();
        sift_f2s3_chk_test_bump(1, 1);
        sift_pg_base::host_result!(sift_f2s3_chk_heap_range_scan_try(
            heap.cast(),
            index.as_ptr(),
            snap,
            (&raw mut state).cast(),
            moves
        ))?;
        // An index that does not know every delete keeps rows the table lost: its reads look at the heap.
        let extra = state.tracker.shown_only();
        if extra != 0 && track_readiness(index, &*heap.cast::<HostRel>(), snap.as_ref())?.0 == SIFT_SCOPE_READY {
            return Err(corrupt_err(format!("Rows that the index shows and the table does not have: {extra}.")));
        }
        sift_f2s3_chk_test_bump(2, 1);
        while state.tracker.next_pass() {
            scan_index(&mut state)?;
        }
        Ok(())
    }
}
pub unsafe extern "C" fn sift_f2_check_heap(index: *mut HostRel) {
    unsafe { pg_rs_call(index, |eb| run_ffi(eb, || check_heap_impl(&*index))) };
}
#[unsafe(no_mangle)]
pub static sift_fn_tbl_22_heap: sift_pg_base::FnTable<5> = sift_pg_base::FnTable([
    sift_f2s3_chk_run_units_rs as *const (),
    sift_f2s3_chk_heap_mark_rs as *const (),
    sift_f2s3_chk_heap_tid_step_rs as *const (),
    sift_f2s3_chk_heap_recheck_slice_rs as *const (),
    sift_f2s3_chk_heap_recheck_clear_rs as *const (),
]);
