use core::ptr;

use sift_abi::HostRel;
use sift_f2_l0::l0_stage_algo::{del_htab_cap, del_htab_find, del_htab_insert, del_htab_rebuild, del_htab_remove};
use sift_host::SiftError;
use sift_pg_table::types::CTxnStage;

use super::rb_alloc_typed;
use crate::f2::storage::common::{corrupt_err, raw_slice_mut, scope_free};
use crate::f2::storage::l0::ops::{CStageDel, sift_r3_l0_phase_visit, sift_stage_peek, sift_vis_deleted};

/// The deletes a stage holds back.
///
/// # Safety
/// No other borrow of them is live, and the stage outlives this one.
#[inline]
pub(super) unsafe fn dels_of<'a>(st: *const CTxnStage) -> &'a mut [CStageDel] {
    unsafe { raw_slice_mut((*st).dels, (*st).ndels.max(0) as usize) }
}

/// The table that finds a delete by its heap address.
unsafe fn index_of<'a>(st: *const CTxnStage) -> &'a mut [u32] {
    unsafe { raw_slice_mut((*st).del_htab, (*st).del_htab_cap as usize) }
}

unsafe fn index_deletes(st: *mut CTxnStage) {
    unsafe {
        sift_r3_l0_phase_visit(0);
        let dels = dels_of(st);
        del_htab_rebuild(index_of(st), dels.len(), |at| dels[at].tid);
    }
}

unsafe fn find_delete<'a>(st: *const CTxnStage, tid: u64) -> Option<&'a CStageDel> {
    unsafe {
        if st.is_null() || (*st).ndels <= 0 {
            return None;
        }
        let dels = dels_of(st);
        let at = del_htab_find(index_of(st), tid, |at| dels[at].tid);
        usize::try_from(at).ok().map(|at| &dels[at])
    }
}

unsafe fn del_index_remove(st: *mut CTxnStage, at: usize) -> Result<(), SiftError> {
    let removed = unsafe {
        let dels = dels_of(st);
        del_htab_remove(index_of(st), at, |at| dels[at].tid)
    };
    if removed {
        Ok(())
    } else {
        Err(corrupt_err(format!("sift: the index of the staged deletes does not name delete {at}")))
    }
}

pub unsafe fn sift_r3_stage_del_index_reset(st: *mut CTxnStage) -> Result<(), SiftError> {
    unsafe {
        sift_r3_l0_phase_visit(1);
        let cap = del_htab_cap(dels_of(st).len() as u32);
        if !(*st).del_htab.is_null() && (*st).del_htab_cap != cap {
            scope_free((*st).del_htab);
            (*st).del_htab = ptr::null_mut();
        }
        if (*st).del_htab.is_null() {
            (*st).del_htab = rb_alloc_typed((*st).cx, cap as usize, false)?;
        }
        (*st).del_htab_cap = cap;
        index_deletes(st);
        Ok(())
    }
}

pub unsafe fn sift_stage_del_index_add(st: *mut CTxnStage, at: usize) {
    unsafe { del_htab_insert(index_of(st), at, dels_of(st)[at].tid) };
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
        let Some(del) = find_delete(sift_stage_peek(rel), tid) else {
            return false;
        };
        (*xmax, *cmax, *has_succ, *succ) = (del.xmax, del.cmax, del.is_update, del.succ_tid);
        true
    }
}

pub unsafe fn sift_stage_delete_sub(st: *const CTxnStage, tid: u64) -> u32 {
    unsafe { find_delete(st, tid).map_or(0, |del| del.subxid) }
}

pub unsafe fn sift_r3_stage_del_end_sub(st: *mut CTxnStage, sub: u32, parent: u32) -> Result<(), SiftError> {
    unsafe {
        if !(*st).dels_disordered {
            let first = dels_of(st).iter().rposition(|del| del.subxid != sub).map_or(0, |before| before + 1);
            if parent != 0 {
                dels_of(st)[first..].iter_mut().for_each(|del| del.subxid = parent);
            } else {
                for at in (first..dels_of(st).len()).rev() {
                    del_index_remove(st, at)?;
                    (*st).ndels -= 1;
                }
            }
            return Ok(());
        }
        let dels = dels_of(st);
        let mut kept = 0;
        for at in 0..dels.len() {
            let mut del = dels[at];
            if del.subxid == sub {
                if parent == 0 {
                    continue;
                }
                del.subxid = parent;
            }
            dels[kept] = del;
            kept += 1;
        }
        if kept < dels.len() {
            (*st).ndels = kept as i32;
            sift_r3_stage_del_index_reset(st)?;
        }
        Ok(())
    }
}

pub unsafe fn sift_r3_stage_del_stream(
    st: *mut CTxnStage,
    snap: *mut sift_abi::HostSnap,
    mut emit: impl FnMut(&mut [u64]) -> Result<(), SiftError>,
) -> Result<(), SiftError> {
    unsafe {
        sift_r3_l0_phase_visit(2);
        if st.is_null() || (*st).ndels == 0 {
            return Ok(());
        }
        sift_host::sort::sort_by_key(dels_of(st), |del| del.tid);
        (*st).dels_disordered = true;
        index_deletes(st);
        let mut ids = [0u64; 128];
        let mut n = 0;
        for del in dels_of(st).iter().filter(|del| sift_vis_deleted(del.xmax, del.cmax, snap)) {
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
