use super::host_palloc;
use crate::cube::abi::ScopePartitionV3C;
pub use crate::f2::scope::store::common::CSiftScopePartMapEntry;
use crate::scope::store::lineage::remap::CSiftScopeGenSwap;

use core::mem::size_of;
use core::ptr;
use sift_f2_scope_store::lineage_handoff::HandoffMapPlanOutput;

use sift_f2_scope_store::slot_dims::compute_exact_mask;
use sift_host::SiftError;
pub use sift_pg_f2_storage::host::{CSiftScopeListEnum, CSiftScopeListMeasure};
const _: () = assert!(size_of::<CSiftScopePartMapEntry>() == 16);
const _: () = assert!(size_of::<ScopePartitionV3C>() == 40);
const _: () = assert!(size_of::<CSiftScopeListEnum>() == 68);
const _: () = assert!(size_of::<CSiftScopeListMeasure>() == 848);
pub(super) use crate::guard::opt_slice;
pub(super) fn alloc_copy_host<T: Copy>(src: &[T]) -> Result<*mut T, sift_host::SiftError> {
    if src.is_empty() {
        return Ok(ptr::null_mut());
    }
    let raw = host_palloc(core::mem::size_of_val(src), false)?.cast::<T>();
    unsafe { sift_pg_base::guard::write_slice(raw, src.as_ref()) };
    Ok(raw)
}
pub(super) fn alloc_copy_min1<T: Copy>(src: &[T]) -> Result<*mut T, sift_host::SiftError> {
    let raw = host_palloc(src.len().max(1) * size_of::<T>(), false)?.cast::<T>();
    unsafe { sift_pg_base::guard::write_slice(raw, src.as_ref()) };
    Ok(raw)
}
/* ---- 1. lineage_handoff.c FFI ---- */
pub(super) struct HandoffMapArrays {
    pub new_parts: *mut CSiftScopePartMapEntry,
    pub owners: *mut u64,
    pub remap: *mut u32,
    pub gen_swaps: *mut CSiftScopeGenSwap,
    pub ngen_swaps: u32,
}
pub(super) fn alloc_handoff_map_arrays(plan: &HandoffMapPlanOutput) -> Result<HandoffMapArrays, SiftError> {
    let c_parts: Vec<CSiftScopePartMapEntry> = plan
        .parts
        .iter()
        .map(|p| CSiftScopePartMapEntry {
            part_gen: p.part_gen,
            base_granule_idx: p.base_granule_idx,
            ngranules: p.ngranules,
        })
        .collect();
    let c_swaps: Vec<CSiftScopeGenSwap> =
        plan.gen_swaps.iter().map(|&(old_gen, new_gen)| CSiftScopeGenSwap { old_gen, new_gen }).collect();
    let new_parts = alloc_copy_host(&c_parts)?;
    let owners = match &plan.owners {
        Some(ow) => alloc_copy_host(ow)?,
        None => ptr::null_mut(),
    };
    let remap = match &plan.remap {
        Some(rm) => alloc_copy_host(rm)?,
        None => ptr::null_mut(),
    };
    Ok(HandoffMapArrays {
        new_parts,
        owners,
        remap,
        gen_swaps: alloc_copy_host(&c_swaps)?,
        ngen_swaps: c_swaps.len() as u32,
    })
}
/* ---- 3. slot.c & dims.c FFI ---- */
pub(crate) fn sift_rs_f2b_exact_mask(exc_cols: &[u32], phys: u32, mask_out: &mut u64) -> bool {
    let (mask, exact) = compute_exact_mask(exc_cols, phys);
    *mask_out = mask;
    exact
}
