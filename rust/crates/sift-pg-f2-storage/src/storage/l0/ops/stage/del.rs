use sift_abi::HostRel;
use sift_f2_l0::staged_deletes::{StagedDelete, StagedDeletes};
use sift_host::SiftError;

use crate::f2::storage::l0::ops::{sift_r3_l0_phase_visit, sift_stage_peek, sift_vis_deleted};

fn visit_reindex() {
    sift_r3_l0_phase_visit(1);
    sift_r3_l0_phase_visit(0);
}

pub(super) fn add_delete(dels: &mut StagedDeletes, del: StagedDelete) -> Result<(), SiftError> {
    if dels.is_index_full() {
        visit_reindex();
    }
    Ok(dels.push(del)?)
}

pub(super) fn reindex(dels: &mut StagedDeletes) -> Result<(), SiftError> {
    visit_reindex();
    Ok(dels.reindex()?)
}

pub unsafe fn sift_stage_find_delete(rel: &HostRel, tid: u64) -> Option<StagedDelete> {
    unsafe { sift_stage_peek(rel).as_ref() }?.dels.find(tid).copied()
}

pub unsafe fn sift_r3_stage_del_stream(
    dels: Option<&mut StagedDeletes>,
    snap: Option<&sift_abi::HostSnap>,
    mut emit: impl FnMut(&mut [u64]) -> Result<(), SiftError>,
) -> Result<(), SiftError> {
    unsafe {
        sift_r3_l0_phase_visit(2);
        let Some(dels) = dels.filter(|d| !d.is_empty()) else { return Ok(()) };
        let snap = snap.ok_or_else(|| SiftError::invariant("staged deletes require a snapshot"))?;
        dels.sort_by_tid();
        reindex(dels)?;
        let mut ids = [0u64; 128];
        let mut n = 0;
        for del in dels.iter().filter(|del| sift_vis_deleted(del.xmax, del.cmax, snap)) {
            if n == ids.len() {
                emit(&mut ids)?;
                n = 0;
            }
            ids[n] = del.tid;
            n += 1;
        }
        if n > 0 {
            emit(&mut ids[..n])?;
        }
        Ok(())
    }
}
