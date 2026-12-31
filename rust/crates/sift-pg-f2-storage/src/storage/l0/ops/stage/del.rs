use sift_abi::HostRel;
use sift_f2_l0::staged_deletes::{StagedDelete, StagedDeletes};
use sift_host::SiftError;
use sift_pg_table::types::CTxnStage;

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

pub unsafe fn sift_stage_find_delete(
    rel: *mut HostRel,
    tid: u64,
    xmax: *mut u32,
    cmax: *mut u32,
    has_succ: *mut bool,
    succ: *mut u64,
) -> bool {
    unsafe {
        let Some(del) = sift_stage_peek(rel).as_ref().and_then(|st| st.dels.find(tid)) else {
            return false;
        };
        (*xmax, *cmax, *has_succ, *succ) = (del.xmax, del.cmax, del.is_update, del.succ_tid);
        true
    }
}

pub unsafe fn sift_stage_delete_sub(st: *const CTxnStage, tid: u64) -> u32 {
    unsafe { st.as_ref() }.and_then(|st| st.dels.find(tid)).map_or(0, |del| del.subxid)
}

pub unsafe fn sift_r3_stage_del_stream(
    dels: Option<&mut StagedDeletes>,
    snap: *mut sift_abi::HostSnap,
    mut emit: impl FnMut(&mut [u64]) -> Result<(), SiftError>,
) -> Result<(), SiftError> {
    unsafe {
        sift_r3_l0_phase_visit(2);
        let Some(dels) = dels.filter(|d| !d.is_empty()) else { return Ok(()) };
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
