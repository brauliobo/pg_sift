use super::host_palloc;
pub use crate::f2::scope::store::common::{CScopePartitionV3, CSiftScopePartMapEntry};
use crate::scope::store::lineage::remap::{CScopeGenerationRunV3, CSiftScopeGenSwap};
use core::ffi::c_char;
use core::mem::size_of;
use core::{ptr, slice};
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_scope_store::lineage_handoff::{HandoffMapPlanOutput, V3GenRunLike};
use sift_f2_scope_store::list_meas::compute_elem_offsets;
use sift_f2_scope_store::slot_dims::{
    compute_exact_mask, gen_map_capacity, gen_map_find, gen_map_put, plan_dict_binary_search,
};
use sift_host::SiftError;
pub use sift_pg_f2_storage::host::{CSiftScopeListEnum, CSiftScopeListMeasure};
const _: () = assert!(size_of::<CSiftScopePartMapEntry>() == 16);
const _: () = assert!(size_of::<CScopePartitionV3>() == 40);
const _: () = assert!(size_of::<CSiftScopeListEnum>() == 68);
const _: () = assert!(size_of::<CSiftScopeListMeasure>() == 848);
impl V3GenRunLike for CScopeGenerationRunV3 {
    #[inline]
    fn local_base(&self) -> u64 {
        self.local_base
    }
    #[inline]
    fn part_gen(&self) -> u64 {
        self.part_gen
    }
    #[inline]
    fn physical_first(&self) -> u32 {
        self.physical_first
    }
    #[inline]
    fn granule_count(&self) -> u32 {
        self.granule_count
    }
    #[inline]
    fn add_granule_count(&mut self, delta: u32) {
        self.granule_count += delta;
    }
}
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
pub(super) fn alloc_handoff_map_arrays(
    plan: &HandoffMapPlanOutput,
) -> Result<HandoffMapArrays, SiftError> {
    let c_parts: Vec<CSiftScopePartMapEntry> = plan
        .parts
        .iter()
        .map(|p| CSiftScopePartMapEntry {
            part_gen: p.part_gen,
            base_granule_idx: p.base_granule_idx,
            ngranules: p.ngranules,
        })
        .collect();
    let c_swaps: Vec<CSiftScopeGenSwap> = plan
        .gen_swaps
        .iter()
        .map(|&(old_gen, new_gen)| CSiftScopeGenSwap { old_gen, new_gen })
        .collect();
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
/* ---- 2. list_meas.c FFI ---- */
pub(crate) unsafe fn sift_rs_f2b_list_elem_offsets(
    lens: *const i64,
    len_null: *const bool,
    nr: u32,
    eoff_out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        {
            let _f = || {
                {
                    let ls = opt_slice(lens, nr as usize);
                    let nl = opt_slice(len_null, nr as usize);
                    let eoff = compute_elem_offsets(ls, nl);
                    sift_pg_base::guard::write_slice(eoff_out, eoff.as_ref());
                }
                Ok(())
            };
            sift_pg_base::guard::run_ffi(err, _f)
        }
    }
}
/* ---- 3. slot.c & dims.c FFI ---- */
pub(crate) extern "C" fn sift_rs_f2b_gen_map_cap(expected: u32) -> u32 {
    gen_map_capacity(expected)
}
pub(crate) unsafe fn sift_rs_f2b_gen_map_put(
    gens: *mut u64,
    vals: *mut u32,
    mask: u32,
    gen_val: u64,
    val: u32,
) -> u32 {
    let cap = (mask as usize) + 1;
    let (gs, vs) = unsafe {
        (
            slice::from_raw_parts_mut(gens, cap),
            slice::from_raw_parts_mut(vals, cap),
        )
    };
    gen_map_put(gs, vs, mask, gen_val, val)
}
pub(crate) unsafe fn sift_rs_f2b_gen_map_find(
    gens: *const u64,
    vals: *const u32,
    mask: u32,
    gen_val: u64,
    val_out: *mut u32,
) -> bool {
    unsafe {
        let cap = (mask as usize) + 1;
        let (gs, vs) = (
            slice::from_raw_parts(gens, cap),
            slice::from_raw_parts(vals, cap),
        );
        if let Some(v) = gen_map_find(gs, vs, mask, gen_val) {
            *val_out = v;
            true
        } else {
            false
        }
    }
}
pub(crate) unsafe fn sift_rs_f2b_exact_mask(
    exc_cols: *const u32,
    nexc: u32,
    phys: u32,
    mask_out: &mut u64,
) -> bool {
    let cols = unsafe { opt_slice(exc_cols, nexc as usize) };
    let (mask, exact) = compute_exact_mask(cols, phys);
    *mask_out = mask;
    exact
}
pub(crate) unsafe fn sift_rs_f2b_plan_dict_find(
    strs: *const *const c_char,
    lens: *const u32,
    n: u32,
    target: *const c_char,
    tlen: u32,
) -> i64 {
    if n == 0 || strs.is_null() || lens.is_null() {
        return -1;
    }
    unsafe {
        let s_sl = slice::from_raw_parts(strs, n as usize);
        let l_sl = slice::from_raw_parts(lens, n as usize);
        let tgt = opt_slice(target.cast::<u8>(), tlen as usize);
        plan_dict_binary_search(
            n as usize,
            |i| opt_slice(s_sl[i].cast::<u8>(), l_sl[i] as usize),
            tgt,
        )
        .map_or(-1, |idx| idx as i64)
    }
}
