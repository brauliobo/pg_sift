//! Format 2 `aminsert`, settled manifest, `ambulkdelete`, `amvacuumcleanup`,
//! and `sift_f2_track_probe_heap` (replaces `src/host_pg/f2_root_pg_write.c`).

use core::cell::RefCell;
use core::ffi::{c_int, c_void};
use core::mem::zeroed;
use core::ptr;

use sift_abi::format::SIFT_PART_FLAG_BUILT;
use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_part::probe_write::{
    GranuleScanRunC, PendDelRecC, ProbeDeadHitC, cic_should_defer_slabs, plan_granule_scan_runs,
    should_probe_part, sort_and_group_probe_hits,
};
use sift_host::SiftError;

use crate::c_host::sift_host_free;
use crate::f2d_storage_ffi::abi_structs::{CSiftManifestRead, CSiftPartitionEntry};
use crate::f2d_storage_ffi::err_from_buf;
use crate::f2d_storage_ffi::pg_prims::{
    sift_f2_pg_horizon_vac_begin_try, sift_f2_pg_mf_read_range_try,
};
use crate::guard::{opt_slice, run_ffi};
use crate::r3_core_ffi::horizon::sift_horizon_vacuum_read_end;
use crate::r3_f2_pc_ffi::{pg_rs_call, pg_rs_call_out};

const SIFT_MAX_PART_LEVEL: u8 = 2;

#[derive(Copy, Clone, Default, Debug)]
struct VacStatsAccum {
    parts_clean_skipped: u64,
    parts_sparse_probed: u64,
    parts_tid_scanned: u64,
    granules_clean_skipped: u64,
    granules_tid_scanned: u64,
    sparse_hash_probes: u64,
    slab_rows_offered: u64,
}

struct WriteGlobals {
    vac: VacStatsAccum,
    cic_scope_validating: bool,
    cic_scope_deferred_slabs: bool,
}

thread_local! {
    static WRITE_ST: RefCell<WriteGlobals> = RefCell::new(WriteGlobals {
        vac: VacStatsAccum::default(),
        cic_scope_validating: false,
        cic_scope_deferred_slabs: false,
    });
}

#[repr(C)]
#[derive(Copy, Clone, Default, Debug)]
pub struct CVacStatsOut {
    pub parts_clean_skipped: i64,
    pub parts_sparse_probed: i64,
    pub parts_tid_scanned: i64,
    pub granules_clean_skipped: i64,
    pub granules_tid_scanned: i64,
    pub sparse_hash_probes: i64,
    pub slab_rows_offered: i64,
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2s3_vac_stats_rs(reset: bool, out: *mut CVacStatsOut) {
    WRITE_ST.with(|c| {
        let mut st = c.borrow_mut();
        unsafe {
            *out = CVacStatsOut {
                parts_clean_skipped: st.vac.parts_clean_skipped as i64,
                parts_sparse_probed: st.vac.parts_sparse_probed as i64,
                parts_tid_scanned: st.vac.parts_tid_scanned as i64,
                granules_clean_skipped: st.vac.granules_clean_skipped as i64,
                granules_tid_scanned: st.vac.granules_tid_scanned as i64,
                sparse_hash_probes: st.vac.sparse_hash_probes as i64,
                slab_rows_offered: st.vac.slab_rows_offered as i64,
            };
        }
        if reset {
            st.vac = VacStatsAccum::default();
        }
    });
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_f2s3_vac_stat_bump_rs(which: c_int, delta: u64) {
    WRITE_ST.with(|c| {
        let v = &mut c.borrow_mut().vac;
        match which {
            0 => v.parts_clean_skipped += delta,
            1 => v.parts_sparse_probed += delta,
            2 => v.parts_tid_scanned += delta,
            3 => v.granules_clean_skipped += delta,
            4 => v.granules_tid_scanned += delta,
            5 => v.sparse_hash_probes += delta,
            6 => v.slab_rows_offered += delta,
            _ => {}
        }
    });
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_f2s3_write_should_probe_part_rs(
    has_probe: bool,
    probe_all: bool,
    level: u8,
    flags: u16,
) -> bool {
    should_probe_part(
        has_probe,
        probe_all,
        level,
        flags,
        SIFT_PART_FLAG_BUILT as u16,
        SIFT_MAX_PART_LEVEL,
    )
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2s3_write_plan_gran_runs_rs(
    skip: *const bool,
    ng: u32,
    batch_granules: u32,
    runs_out: *mut GranuleScanRunC,
    skipped_out: *mut u32,
) -> c_int {
    let sl = unsafe { opt_slice(skip, ng as usize) };
    let (runs, skipped) = plan_granule_scan_runs(sl, batch_granules);
    let cnt = runs.len().min(ng as usize);
    for (i, r) in runs.iter().take(cnt).enumerate() {
        unsafe { *runs_out.add(i) = *r };
    }
    if !skipped_out.is_null() {
        unsafe { *skipped_out = skipped };
    }
    cnt as c_int
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2s3_write_apply_probe_hits_rs(
    rel: *mut c_void,
    spec: *const c_void,
    stats: *mut c_void,
    slots: *const CSiftPartitionEntry,
    nslots: c_int,
    hits_in: *const ProbeDeadHitC,
    nhits: c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        run_ffi(err, || {
            let len = usize::try_from(nhits).unwrap_or(0);
            if len == 0 {
                return Ok(());
            }
            let mut hits = opt_slice(hits_in, len).to_vec();
            let mut recs = vec![
                PendDelRecC {
                    tid: 0,
                    xmax: 0,
                    cmax: 0
                };
                len
            ];
            let runs = sort_and_group_probe_hits(&mut hits, &mut recs);
            let nsl = usize::try_from(nslots).unwrap_or(0);
            let mut ceb = SiftErrBuf::zeroed();
            for run in runs {
                let pslot = usize::from(run.part_slot);
                if pslot >= nsl {
                    return Err(SiftError::Invariant {
                        msg: format!("sift: probe part_slot {pslot} out of range {nsl}"),
                    });
                }
                let e = &*slots.add(pslot);
                let start = usize::try_from(run.start).unwrap_or(0);
                let st = sift_f2s3_wr_apply_del_bulk_try(
                    rel,
                    spec,
                    stats,
                    e,
                    recs.as_ptr().add(start),
                    run.count as c_int,
                    &mut ceb,
                );
                if st != SiftStatus::Ok {
                    return Err(err_from_buf(st, &ceb));
                }
            }
            Ok(())
        })
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_f2s3_write_set_cic_scope_rs(validating: bool, deferred_out: *mut bool) {
    WRITE_ST.with(|c| {
        let mut st = c.borrow_mut();
        if !validating && !deferred_out.is_null() {
            unsafe { *deferred_out = st.cic_scope_deferred_slabs };
        }
        st.cic_scope_validating = validating;
        st.cic_scope_deferred_slabs = false;
    });
}

use super::dml_prims::{
    sift_f2s3_wr_ambulkdelete_try, sift_f2s3_wr_aminsert_try, sift_f2s3_wr_amvacuumcleanup_try,
    sift_f2s3_wr_apply_del_bulk_try, sift_f2s3_wr_overlay_rows, sift_f2s3_wr_part_heads_try,
    sift_f2s3_wr_probe_index_parts_try, sift_f2s3_wr_settle_entry_try, sift_f2s3_wr_step_spent,
};

#[allow(clippy::too_many_arguments)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_aminsert(
    index: *mut c_void,
    values: *mut c_void,
    isnull: *mut bool,
    heap_tid: *mut c_void,
    heap: *mut c_void,
    check_unique: c_int,
    index_unchanged: bool,
    index_info: *mut c_void,
) -> bool {
    unsafe {
        pg_rs_call_out(index, false, |out, eb| {
            sift_f2s3_wr_aminsert_try(
                index,
                values,
                isnull,
                heap_tid,
                heap,
                check_unique,
                index_unchanged,
                index_info,
                out,
                eb,
            )
        })
    }
}

unsafe fn try_settled_manifest_impl(
    rel: *mut c_void,
    spec: *const c_void,
    budget: u64,
    out: *mut CSiftManifestRead,
) -> Result<bool, SiftError> {
    let mut mr: CSiftManifestRead = unsafe { zeroed() };
    let mut eb = SiftErrBuf::zeroed();
    let st =
        unsafe { sift_f2_pg_mf_read_range_try(rel, ptr::null(), ptr::null(), &mut mr, &mut eb) };
    if st != SiftStatus::Ok {
        return Err(err_from_buf(st, &eb));
    }
    let validating = WRITE_ST.with(|c| c.borrow().cic_scope_validating);
    let mut defer_slabs = false;
    let nu = usize::try_from(mr.n).unwrap_or(0);
    if validating {
        let mut part_rows = 0u64;
        let mut slab_rows = 0u64;
        for i in 0..nu {
            let e = unsafe { &*mr.entries.add(i) };
            part_rows += e.total_rows;
            let mut l0 = INVALID_BLOCK_NUMBER;
            let mut pd = INVALID_BLOCK_NUMBER;
            let mut srows = 0u64;
            let st = unsafe {
                sift_f2s3_wr_part_heads_try(rel, e, &mut l0, &mut pd, &mut srows, true, &mut eb)
            };
            if st != SiftStatus::Ok {
                unsafe { sift_host_free(mr.entries.cast()) };
                return Err(err_from_buf(st, &eb));
            }
            slab_rows += srows;
        }
        let overlay = unsafe { sift_f2s3_wr_overlay_rows(part_rows) };
        if cic_should_defer_slabs(slab_rows, overlay) {
            defer_slabs = true;
            WRITE_ST.with(|c| c.borrow_mut().cic_scope_deferred_slabs = true);
        }
    }
    let mut changed = false;
    for i in 0..nu {
        if unsafe { sift_f2s3_wr_step_spent(budget) } {
            break;
        }
        let e = unsafe { &*mr.entries.add(i) };
        let mut l0 = INVALID_BLOCK_NUMBER;
        let mut pd = INVALID_BLOCK_NUMBER;
        let mut dummy = 0u64;
        let st = unsafe {
            sift_f2s3_wr_part_heads_try(rel, e, &mut l0, &mut pd, &mut dummy, false, &mut eb)
        };
        if st != SiftStatus::Ok {
            unsafe { sift_host_free(mr.entries.cast()) };
            return Err(err_from_buf(st, &eb));
        }
        if !defer_slabs && l0 != INVALID_BLOCK_NUMBER {
            let mut ch = false;
            let st = unsafe { sift_f2s3_wr_settle_entry_try(rel, spec, e, 0, &mut ch, &mut eb) };
            if st != SiftStatus::Ok {
                unsafe { sift_host_free(mr.entries.cast()) };
                return Err(err_from_buf(st, &eb));
            }
            changed |= ch;
        }
        if unsafe { sift_f2s3_wr_step_spent(budget) } {
            break;
        }
        if !defer_slabs && pd != INVALID_BLOCK_NUMBER {
            let mut ch = false;
            let st = unsafe { sift_f2s3_wr_settle_entry_try(rel, spec, e, 1, &mut ch, &mut eb) };
            if st != SiftStatus::Ok {
                unsafe { sift_host_free(mr.entries.cast()) };
                return Err(err_from_buf(st, &eb));
            }
            changed |= ch;
        }
        if unsafe { sift_f2s3_wr_step_spent(budget) } {
            break;
        }
        let mut ch = false;
        let st = unsafe { sift_f2s3_wr_settle_entry_try(rel, spec, e, 2, &mut ch, &mut eb) };
        if st != SiftStatus::Ok {
            unsafe { sift_host_free(mr.entries.cast()) };
            return Err(err_from_buf(st, &eb));
        }
        changed |= ch;
    }
    if unsafe { sift_f2s3_wr_step_spent(budget) } {
        unsafe { sift_host_free(mr.entries.cast()) };
        return Ok(false);
    }
    if changed {
        unsafe { sift_host_free(mr.entries.cast()) };
        let st = unsafe {
            sift_f2_pg_mf_read_range_try(rel, ptr::null(), ptr::null(), &mut mr, &mut eb)
        };
        if st != SiftStatus::Ok {
            return Err(err_from_buf(st, &eb));
        }
    }
    unsafe { *out = mr };
    Ok(true)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_try_settled_manifest(
    rel: *mut c_void,
    spec: *const c_void,
    budget: u64,
    out: *mut CSiftManifestRead,
) -> bool {
    unsafe {
        pg_rs_call_out(rel, false, |res, eb| {
            run_ffi(eb, || {
                *res = try_settled_manifest_impl(rel, spec, budget, out)?;
                Ok(())
            })
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_settled_manifest(
    rel: *mut c_void,
    spec: *const c_void,
) -> CSiftManifestRead {
    let mut mr: CSiftManifestRead = unsafe { zeroed() };
    unsafe {
        let _ = sift_f2_try_settled_manifest(rel, spec, u64::MAX, &mut mr);
    }
    mr
}

pub(crate) unsafe fn track_probe_heap_try(
    rel: *mut c_void,
    heap: *mut c_void,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        run_ffi(eb, || {
            let mut ceb = SiftErrBuf::zeroed();
            let st = sift_f2_pg_horizon_vac_begin_try(rel, &mut ceb);
            if st != SiftStatus::Ok {
                return Err(err_from_buf(st, &ceb));
            }
            let mut stats = [0u8; 128];
            let st = sift_f2s3_wr_probe_index_parts_try(
                rel,
                heap,
                stats.as_mut_ptr().cast(),
                ptr::null(),
                ptr::null_mut(),
                false,
                true,
                &mut ceb,
            );
            sift_horizon_vacuum_read_end(rel);
            if st != SiftStatus::Ok {
                return Err(err_from_buf(st, &ceb));
            }
            Ok(())
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_track_probe_heap(rel: *mut c_void, heap: *mut c_void) {
    unsafe {
        pg_rs_call(rel, |eb| track_probe_heap_try(rel, heap, eb));
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_ambulkdelete(
    info: *mut c_void,
    stats: *mut c_void,
    callback: *const c_void,
    callback_state: *mut c_void,
) -> *mut c_void {
    unsafe {
        pg_rs_call_out(ptr::null_mut(), ptr::null_mut(), |out, eb| {
            sift_f2s3_wr_ambulkdelete_try(info, stats, callback, callback_state, out, eb)
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_amvacuumcleanup(
    info: *mut c_void,
    stats: *mut c_void,
) -> *mut c_void {
    unsafe {
        pg_rs_call_out(ptr::null_mut(), ptr::null_mut(), |out, eb| {
            sift_f2s3_wr_amvacuumcleanup_try(info, stats, out, eb)
        })
    }
}
