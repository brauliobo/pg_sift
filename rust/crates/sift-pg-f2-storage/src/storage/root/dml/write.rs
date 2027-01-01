use crate::c::sift_host_free;
use crate::f2::storage::abi::consts::SIFT_MAX_PART_LEVEL;
use crate::f2::storage::abi::structs::{CSiftManifestRead, CSiftPartitionEntry};
use crate::f2::storage::common::pg_rs_call_out;
use crate::f2::storage::root::pg_prims::{sift_f2_pg_horizon_vac_begin_try, sift_f2_pg_mf_read_range_try};
use crate::host::sift_horizon_vacuum_read_end;
use core::cell::RefCell;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::HostRel;
use sift_abi::format::SIFT_PART_FLAG_BUILT;
use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_f2_part::probe_write::{
    PendDelRecC, ProbeDeadHitC, cic_should_defer_slabs, should_probe_part, sort_and_group_probe_hits,
};

use sift_f2_wire::root_dml_write_records::{VacStatsAccum, WriteGlobals};
use sift_host::SiftError;
use sift_pg_base::pg::frame::global as pg_global;
sift_pg_base::pg_backend_local! {
    static WRITE_ST: RefCell<WriteGlobals> = RefCell::new(WriteGlobals {
        vac: VacStatsAccum::default(),
        cic_scope_validating: false,
        cic_scope_deferred_slabs: false,
    });
}
#[cfg(feature = "testing")]
pub(crate) fn sift_f2s3_vac_stats_rs(reset: bool) -> [i64; 7] {
    WRITE_ST.with(|c| {
        let mut st = c.borrow_mut();
        let fields = [
            st.vac.parts_clean_skipped as i64,
            st.vac.parts_sparse_probed as i64,
            st.vac.parts_tid_scanned as i64,
            st.vac.granules_clean_skipped as i64,
            st.vac.granules_tid_scanned as i64,
            st.vac.sparse_hash_probes as i64,
            st.vac.slab_rows_offered as i64,
        ];
        if reset {
            st.vac = VacStatsAccum::default();
        }
        fields
    })
}
pub(crate) fn sift_f2s3_vac_stat_bump_rs(which: c_int, delta: u64) {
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
pub(crate) fn sift_f2s3_write_should_probe_part_rs(has_probe: bool, probe_all: bool, level: u8, flags: u16) -> bool {
    should_probe_part(has_probe, probe_all, level, flags, SIFT_PART_FLAG_BUILT as u16, SIFT_MAX_PART_LEVEL as u8)
}
pub(super) unsafe fn sift_f2s3_write_apply_probe_hits_rs(
    rel: &HostRel,
    spec: &sift_pg_base::abi::CSiftPartSpec,
    stats: super::write_host::VacCounts<'_>,
    slots: &[CSiftPartitionEntry],
    hits: &mut [ProbeDeadHitC],
) -> Result<(), SiftError> {
    unsafe {
        let len = hits.len();
        if len == 0 {
            return Ok(());
        }
        let mut recs = vec![PendDelRecC { tid: 0, xmax: 0, cmax: 0 }; len];
        let runs = sort_and_group_probe_hits(hits, &mut recs);
        let nsl = slots.len();
        for run in runs {
            let pslot = usize::from(run.part_slot);
            if pslot >= nsl {
                return Err(SiftError::invariant(format!("sift: probe part_slot {pslot} out of range {nsl}")));
            }
            let e = &slots[pslot];
            let start = usize::try_from(run.start).unwrap_or(0);
            sift_f2s3_wr_apply_del_bulk_try(rel, spec, stats, e, &recs[start..start + run.count as usize])?;
        }
        Ok(())
    }
}
pub(crate) fn sift_f2s3_write_set_cic_scope_rs(validating: bool) -> bool {
    WRITE_ST.with(|c| {
        let mut st = c.borrow_mut();
        st.cic_scope_validating = validating;
        core::mem::take(&mut st.cic_scope_deferred_slabs)
    })
}
use crate::storage::root::dml::prims::{
    sift_f2s3_wr_ambulkdelete_try, sift_f2s3_wr_aminsert_try, sift_f2s3_wr_amvacuumcleanup_try,
    sift_f2s3_wr_apply_del_bulk_try, sift_f2s3_wr_overlay_rows, sift_f2s3_wr_part_heads_try,
    sift_f2s3_wr_settle_entry_try, sift_f2s3_wr_step_spent,
};
pub unsafe extern "C" fn sift_f2_aminsert(
    index: *mut HostRel,
    values: *mut c_void,
    isnull: *mut bool,
    heap_tid: *mut c_void,
    heap: *mut HostRel,
    check_unique: c_int,
    index_unchanged: bool,
    index_info: *mut c_void,
) -> bool {
    unsafe {
        pg_rs_call_out(index, false, |out, eb| {
            sift_f2s3_wr_aminsert_try(
                index,
                values.cast(),
                isnull,
                heap_tid.cast(),
                heap,
                check_unique,
                index_unchanged,
                index_info.cast(),
                out,
                eb,
            )
        })
    }
}
unsafe fn try_settled_manifest_impl(
    rel: &HostRel,
    spec: &sift_pg_base::abi::CSiftPartSpec,
    budget: u64,
) -> Result<Option<CSiftManifestRead>, SiftError> {
    unsafe {
        let mut mr: CSiftManifestRead = sift_pg_base::zero::FromZeros::new_zeroed();
        sift_pg_base::host_result!(sift_f2_pg_mf_read_range_try(rel.as_ptr(), ptr::null(), ptr::null(), &mut mr))?;
        let validating = WRITE_ST.with(|c| c.borrow().cic_scope_validating);
        let mut defer_slabs = false;
        let nu = usize::try_from(mr.n).unwrap_or(0);
        if validating {
            let mut part_rows = 0u64;
            let mut slab_rows = 0u64;
            for i in 0..nu {
                let e = &*mr.entries.add(i);
                part_rows += e.total_rows;
                let (_, _, srows) = match sift_f2s3_wr_part_heads_try(rel, e, true) {
                    Ok(v) => v,
                    Err(err) => {
                        sift_host_free(mr.entries);
                        return Err(err);
                    }
                };
                slab_rows += srows;
            }
            let overlay = sift_f2s3_wr_overlay_rows(part_rows);
            if cic_should_defer_slabs(slab_rows, overlay) {
                defer_slabs = true;
                WRITE_ST.with(|c| c.borrow_mut().cic_scope_deferred_slabs = true);
            }
        }
        let mut changed = false;
        for i in 0..nu {
            if sift_f2s3_wr_step_spent(budget) {
                break;
            }
            let e = &*mr.entries.add(i);
            let (l0, pd, _) = match sift_f2s3_wr_part_heads_try(rel, e, false) {
                Ok(v) => v,
                Err(err) => {
                    sift_host_free(mr.entries);
                    return Err(err);
                }
            };
            for (blk, kind) in [(l0, 0), (pd, 1)] {
                if !defer_slabs && blk != INVALID_BLOCK_NUMBER {
                    let ch = match sift_f2s3_wr_settle_entry_try(rel, spec, e, kind) {
                        Ok(v) => v,
                        Err(err) => {
                            sift_host_free(mr.entries);
                            return Err(err);
                        }
                    };
                    changed |= ch;
                }
                if sift_f2s3_wr_step_spent(budget) {
                    break;
                }
            }
            if sift_f2s3_wr_step_spent(budget) {
                break;
            }
            let ch = match sift_f2s3_wr_settle_entry_try(rel, spec, e, 2) {
                Ok(v) => v,
                Err(err) => {
                    sift_host_free(mr.entries);
                    return Err(err);
                }
            };
            changed |= ch;
        }
        if sift_f2s3_wr_step_spent(budget) {
            sift_host_free(mr.entries);
            return Ok(None);
        }
        if changed {
            sift_host_free(mr.entries);
            sift_pg_base::host_result!(sift_f2_pg_mf_read_range_try(rel.as_ptr(), ptr::null(), ptr::null(), &mut mr))?;
        }
        Ok(Some(mr))
    }
}
pub unsafe fn sift_f2_try_settled_manifest(
    rel: &HostRel,
    spec: &sift_pg_base::abi::CSiftPartSpec,
    budget: u64,
) -> Option<CSiftManifestRead> {
    unsafe {
        sift_pg_base::pg::frame::pg_result_out(rel.as_ptr(), None, |res| {
            *res = try_settled_manifest_impl(rel, spec, budget)?;
            Ok(())
        })
    }
}
pub unsafe fn sift_f2_settled_manifest(rel: &HostRel, spec: &sift_pg_base::abi::CSiftPartSpec) -> CSiftManifestRead {
    unsafe {
        sift_f2_try_settled_manifest(rel, spec, u64::MAX).unwrap_or_else(sift_pg_base::zero::FromZeros::new_zeroed)
    }
}
pub(crate) fn track_probe_heap_try(rel: &HostRel, heap: &HostRel) -> Result<(), SiftError> {
    unsafe {
        sift_pg_base::host_result!(sift_f2_pg_horizon_vac_begin_try(rel.as_ptr()))?;
        let (mut live, mut removed) = (0.0, 0.0);
        let res = super::write_host::wr_probe_index_parts_rs(
            rel,
            heap,
            super::write_host::VacCounts::new(&mut live, &mut removed),
            crate::storage::root::HostCallback::default(),
            false,
            true,
        );
        sift_horizon_vacuum_read_end(rel.as_ptr());
        res
    }
}
pub unsafe extern "C" fn sift_f2_ambulkdelete(
    info: *mut sift_pg_sys::pg::IndexVacuumInfo,
    stats: *mut sift_pg_sys::pg::IndexBulkDeleteResult,
    callback: *const c_void,
    callback_state: *mut c_void,
) -> *mut sift_pg_sys::pg::IndexBulkDeleteResult {
    unsafe {
        pg_global::result_out(ptr::null_mut(), |out| {
            *out = sift_f2s3_wr_ambulkdelete_try(
                &mut *info,
                stats.as_mut(),
                crate::storage::root::HostCallback::from_raw(callback, callback_state),
            )?;
            Ok(())
        })
    }
}
pub unsafe extern "C" fn sift_f2_amvacuumcleanup(
    info: *mut sift_pg_sys::pg::IndexVacuumInfo,
    stats: *mut sift_pg_sys::pg::IndexBulkDeleteResult,
) -> *mut sift_pg_sys::pg::IndexBulkDeleteResult {
    unsafe { pg_global::call_out(ptr::null_mut(), |out, eb| sift_f2s3_wr_amvacuumcleanup_try(info, stats, out, eb)) }
}
