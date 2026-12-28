use crate::f2::storage::abi::consts::SIFT_COL_DELTA_FOLD_MAX_PAGES;
use crate::f2::storage::compact::runner::f2cv_op::{
    sift_f2v_limits_cd_fold, sift_f2v_rel_is_index,
};
use crate::f2::storage::compact::runner::pg_try::SIFT_BLCKSZ;
use crate::f2::storage::tier::vac::{
    sift_rs_vac_index_fold_due, sift_rs_vac_rewrite_output_budget,
};
use crate::host::{sift_f2_step_budget, sift_maint_page_write_cost, sift_maint_step_active};
use core::ffi::c_int;
use core::ptr;
use sift_abi::HostRel;
use sift_pg_base::pg::frame::global as pg_global;
use sift_pg_base::pg::frame::pg_result_out;
pub const SIFT_PHASE_RELOCATE: c_int = 3;
pub const SIFT_COL_DELTA_FOLD_MIN_PAGES: u32 = 4;
pub const SIFT_CDDIR_SOFT_FOLD_PAGES: u32 = 256;
pub use sift_pg_table::types::CSiftTailShrinkResult;
/// C-ABI mirror of `SiftSlabDue` (`src/col/f2/del/slab.h`, 16 bytes).
#[repr(C)]
#[derive(Copy, Clone, Default, Debug)]
pub struct CSiftSlabDue {
    pub state: c_int,
    pub head: u32,
    pub wait_xid: u64,
}
/// C-ABI mirror of `SiftColMetaPageData` (432 bytes, fields used in vacuum).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftColMeta {
    pub common: [u8; 32],
    pub _pad0: u32,
    pub state_flags: u32,
    pub next_gen: u64,
    pub _pad1: u64,
    pub manifest_version: u64,
    pub _pad2: [u8; 12],
    pub high_water: u32,
    pub _pad3: u32,
    pub npartitions: u32,
    pub total_rows: u64,
    pub total_dead: u64,
    pub _pad4: [u8; 32],
    pub scope_dir_gen: u64,
    pub _pad5: [u8; 24],
    pub tier_dir_gen: u64,
    pub jrnl_blk: u32,
    pub _pad6: [u8; 44],
    pub failures_consec: u32,
    pub _pad7: [u8; 196],
    pub total_l0: u64,
}
sift_pg_base::from_zeros!(CSiftColMeta);
pub unsafe fn sift_f2_fold_due_raw(rel: *mut HostRel, npages: u32, flags: u16, bytes: u64) -> bool {
    unsafe {
        let (mut max_pages, mut _fb, mut _l0) = (0u32, 0u64, 0u32);
        sift_f2v_limits_cd_fold(&mut max_pages, &mut _fb, &mut _l0);
        if !sift_f2v_rel_is_index(rel) {
            return npages >= SIFT_COL_DELTA_FOLD_MAX_PAGES
                || (npages >= SIFT_COL_DELTA_FOLD_MIN_PAGES
                    && u64::from(npages) * SIFT_BLCKSZ * 64 >= bytes);
        }
        let idx_max = sift_table_f2::col_delta::chain::index_max_pages(bytes, max_pages);
        let ceiling = SIFT_CDDIR_SOFT_FOLD_PAGES.min(max_pages).min(idx_max);
        pg_result_out(rel, false, |due| {
            sift_rs_vac_index_fold_due(
                npages,
                flags,
                bytes,
                ceiling,
                SIFT_COL_DELTA_FOLD_MIN_PAGES,
                due,
            )
        })
    }
}

pub fn rewrite_output_budget(spent: u64) -> u64 {
    unsafe {
        let budget = sift_f2_step_budget();
        let cost = sift_maint_page_write_cost(ptr::null_mut(), 1);
        pg_global::result_out(0u64, |out| {
            sift_rs_vac_rewrite_output_budget(budget, spent, cost, out)
        })
    }
}
pub fn sift_f2_vac_output_budget() -> u64 {
    if sift_maint_step_active() {
        rewrite_output_budget(0)
    } else {
        u64::MAX
    }
}
