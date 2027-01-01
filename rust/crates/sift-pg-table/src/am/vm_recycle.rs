use crate::am::vm_clear_orphan::sift_tbl_vm_clear_ranges;
use crate::common::INVALID_BLOCK_NUMBER;
use crate::host::{sift_rs_shm_tid_lease_floor, sift_tbl_vm_active};
use core::cell::RefCell;
use sift_abi::HostRel;
use sift_host::SiftError;
use sift_shm::RelFileLocator;
use sift_table_f2::vm::recycle::{ActiveResvTracker, vm_recycle_compute_gaps, vm_recycle_hash64};
pub use sift_table_f2::vm::recycle::{
    SIFT_VBLK_MAX_RESV, SIFT_VBLK_RUNS_PER_REL, ShmVblkRelPool as CSiftVblkRelPool, ShmVblkResv as CSiftVblkResv,
    ShmVblkRun as CSiftVblkRun,
};
pub use sift_table_f2::vm::state::VmClearRange as CSiftVmClearRange;
sift_pg_base::pg_backend_local! {
    static ACTIVE_RESV: RefCell<ActiveResvTracker> = RefCell::new(ActiveResvTracker::default());
}
use crate::host::sift_shm_manifest_register_invalidator;
use crate::leaf::vm::{
    vmr_attach, vmr_delete, vmr_delete_db, vmr_lookup_copy, vmr_mutate, vmr_register_exit, vmr_rel_loc_temp,
};
pub fn sift_rs_vm_resv_clear(loc: RelFileLocator, token: u64) {
    ACTIVE_RESV.with(|cell| cell.borrow_mut().clear(Some(loc), token));
}
pub fn sift_rs_vm_resv_clear_db(db: u32) {
    ACTIVE_RESV.with(|cell| cell.borrow_mut().clear_db(db));
}
pub fn sift_rs_vm_resv_take_exit(loc_out: &mut RelFileLocator, token_out: &mut u64) -> bool {
    let Some((loc, tok)) = ACTIVE_RESV.with(|cell| cell.borrow_mut().take_exit()) else {
        return false;
    };
    *loc_out = loc;
    *token_out = tok;
    true
}
/* ---- Direct C-ABI exports (`sift_tbl_vm_recycle_*`) ---- */
pub fn sift_tbl_vm_recycle_exit_cb() {
    let (mut loc, mut tok) = (RelFileLocator::default(), 0u64);
    if sift_rs_vm_resv_take_exit(&mut loc, &mut tok) {
        sift_tbl_vm_recycle_confirm(loc, tok);
    }
}
pub fn sift_tbl_vm_recycle_pop(rel: &HostRel, want: u64, min_want: u64, got: &mut u64, resv_token: &mut u64) -> u32 {
    unsafe {
        *got = 0;
        *resv_token = 0;
        let mut loc = RelFileLocator::default();
        let is_temp = vmr_rel_loc_temp(rel, &mut loc);
        if want == 0 || is_temp || !vmr_attach(false) {
            return INVALID_BLOCK_NUMBER;
        }
        vmr_register_exit();
        let (mut out, mut take, mut token) = (INVALID_BLOCK_NUMBER, 0, 0);
        let h = vm_recycle_hash64(loc);
        let _ = vmr_mutate(&loc, h, false, |pool| (out, take, token) = pool.pop_lowest(want, min_want.max(1)));
        if out != INVALID_BLOCK_NUMBER && take > 0 {
            ACTIVE_RESV.with(|c| c.borrow_mut().set(loc, token));
            *resv_token = token;
            *got = u64::from(take);
        }
        out
    }
}
pub fn sift_tbl_vm_recycle_confirm(loc: RelFileLocator, resv_token: u64) {
    if resv_token == 0 {
        return;
    }
    unsafe {
        sift_rs_vm_resv_clear(loc, resv_token);
        if !vmr_attach(false) {
            return;
        }
        let h = vm_recycle_hash64(loc);
        let _ = vmr_mutate(&loc, h, false, |pool| pool.confirm_resv(resv_token));
    }
}
fn recycle_snapshot(rel: &HostRel) -> Option<CSiftVblkRelPool> {
    let mut loc = RelFileLocator::default();
    if unsafe { vmr_rel_loc_temp(rel, &mut loc) } {
        return None;
    }
    vmr_lookup_copy(&loc)
}
pub fn sift_tbl_vm_recycle_gen(rel: &HostRel) -> u64 {
    recycle_snapshot(rel).map_or(0, |pool| pool.pop_gen)
}
pub fn sift_tbl_vm_recycle_drain_runs(rel: &HostRel) {
    let mut loc = RelFileLocator::default();
    unsafe {
        if vmr_rel_loc_temp(rel, &mut loc) || !vmr_attach(false) {
            return;
        }
        let _ = vmr_mutate(&loc, vm_recycle_hash64(loc), false, |pool| pool.nruns = 0);
    }
}
pub fn sift_tbl_vm_recycle_resv_floor(rel: &HostRel, floor: &mut u64) {
    if let Some(pool) = recycle_snapshot(rel) {
        *floor = pool.clamp_resv_floor(*floor);
    }
}
pub unsafe extern "C" fn sift_tbl_vm_recycle_drop_rel(loc: *const RelFileLocator) {
    if let Some(loc) = unsafe { loc.as_ref() } {
        sift_rs_vm_resv_clear(*loc, 0);
        vmr_delete(loc, vm_recycle_hash64(*loc));
    }
}
pub extern "C" fn sift_tbl_vm_recycle_drop_db(db: u32) {
    sift_rs_vm_resv_clear_db(db);
    unsafe {
        if vmr_attach(false) {
            vmr_delete_db(db);
        }
    }
}
pub fn sift_tbl_vm_recycle_init() {
    sift_shm_manifest_register_invalidator(Some(sift_tbl_vm_recycle_drop_rel), Some(sift_tbl_vm_recycle_drop_db));
}
pub fn sift_tbl_vm_recycle_sweep(
    rel: &HostRel,
    mut limit: u64,
    pop_gen_start: u64,
    occ: &[CSiftVmClearRange],
) -> Result<(), SiftError> {
    let mut loc = RelFileLocator::default();
    #[cfg(feature = "testing")]
    let occ = if crate::leaf::cd_test_flag(c"recycle_used_blocks") { &[] } else { occ };
    unsafe {
        if limit == 0 || vmr_rel_loc_temp(rel, &mut loc) {
            return Ok(());
        }
        limit = sift_rs_shm_tid_lease_floor(&loc, limit)?.unwrap_or(limit);
        if limit == 0 || sift_tbl_vm_recycle_gen(rel) != pop_gen_start {
            return Ok(());
        }
        let snap_val = recycle_snapshot(rel).filter(|pool| pool.nresv > 0);
        if snap_val.as_ref().is_some_and(|pool| pool.pop_gen != pop_gen_start) {
            return Ok(());
        }
        vm_recycle_compute_gaps(limit, occ, snap_val.as_ref(), |batch| {
            if batch.is_empty() || sift_tbl_vm_recycle_gen(rel) != pop_gen_start {
                return;
            }
            if sift_tbl_vm_active(rel.as_ptr()) {
                sift_tbl_vm_clear_ranges(rel, batch);
            }
            if !vmr_attach(true) {
                return;
            }
            let h = vm_recycle_hash64(loc);
            let _ = vmr_mutate(&loc, h, true, |pool| pool.push_batch(pop_gen_start, batch));
        });
    }
    Ok(())
}
