use crate::f2::storage::abi::consts::SIFT_COL_DELTA_FOLD_MAX_PAGES;
use crate::f2::storage::compact::runner::f2cv_op::{sift_f2v_limits_cd_fold, sift_f2v_rel_is_index};
use crate::f2::storage::compact::runner::pg_try::SIFT_BLCKSZ;
use core::ffi::c_int;
use core::ptr;
use sift_abi::HostRel;
use sift_f2_compact::vacuum::{vac_index_fold_due, vac_rewrite_output_budget};

pub const SIFT_PHASE_RELOCATE: c_int = 3;
pub const SIFT_COL_DELTA_FOLD_MIN_PAGES: u32 = 4;
pub const SIFT_CDDIR_SOFT_FOLD_PAGES: u32 = 256;
pub use crate::storage::l0::del::CSlabDue as CSiftSlabDue;
pub use sift_f2_manifest::wire::SiftColMetaPageData as CSiftColMeta;
pub use sift_pg_table::types::CSiftTailShrinkResult;
pub unsafe fn sift_f2_fold_due_raw(rel: &HostRel, npages: u32, flags: u16, bytes: u64) -> bool {
    unsafe {
        let (mut max_pages, mut _fb, mut _l0) = (0u32, 0u64, 0u32);
        sift_f2v_limits_cd_fold(&mut max_pages, &mut _fb, &mut _l0);
        if !sift_f2v_rel_is_index(rel) {
            return npages >= SIFT_COL_DELTA_FOLD_MAX_PAGES
                || (npages >= SIFT_COL_DELTA_FOLD_MIN_PAGES && u64::from(npages) * SIFT_BLCKSZ * 64 >= bytes);
        }
        let idx_max = sift_table_f2::col_delta::chain::index_max_pages(bytes, max_pages);
        let ceiling = SIFT_CDDIR_SOFT_FOLD_PAGES.min(max_pages).min(idx_max);
        vac_index_fold_due(npages, flags, bytes, ceiling, SIFT_COL_DELTA_FOLD_MIN_PAGES)
    }
}

pub fn rewrite_output_budget(spent: u64) -> u64 {
    unsafe {
        let budget = (crate::host::bindings().maint.sift_f2_step_budget)();
        let cost = (crate::host::bindings().maint.sift_maint_page_write_cost)(ptr::null_mut(), 1);
        vac_rewrite_output_budget(budget, spent, cost)
    }
}
pub fn sift_f2_vac_output_budget() -> u64 {
    if (crate::host::bindings().maint.sift_maint_step_active)() { rewrite_output_budget(0) } else { u64::MAX }
}
