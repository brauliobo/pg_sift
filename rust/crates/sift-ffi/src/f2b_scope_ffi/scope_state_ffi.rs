//! Thin FFI shims bridging stateful C algorithms in `src/col/f2/scope/`
//! (`lineage_handoff.c`, `list_meas.c`, `slot.c`, `dims.c`) to
//! `#![forbid(unsafe_code)]` `sift-f2-scope-store`.

use core::ffi::c_char;
use core::mem::size_of;
use core::ptr;
use core::slice;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_scope_store::lineage_handoff::{HandoffMapPlanOutput, V3GenRunLike};
use sift_f2_scope_store::list_meas::{LIST_VAL_BYTES, compute_elem_offsets};
use sift_f2_scope_store::slot_dims::{
    compute_exact_mask, gen_map_capacity, gen_map_find, gen_map_put, plan_dict_binary_search,
};
use sift_host::SiftError;

use super::host_palloc;
use super::lineage_remap_ffi::{CScopeGenerationRunV3, CSiftScopeGenSwap};
use crate::ffi_guard;

/// Exact C ABI layout of `SiftScopePartMapEntry` (16 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftScopePartMapEntry {
    pub part_gen: u64,
    pub base_granule_idx: u32,
    pub ngranules: u32,
}

/// Exact C ABI layout of `ScopePartitionV3` (40 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CScopePartitionV3 {
    pub partition_id: u64,
    pub generation_runs_off: u64,
    pub generation_runs_count: u64,
    pub key_directory_off: u64,
    pub key_count: u64,
}

/// Exact C ABI layout of `SiftScopeListEnum` (68 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftScopeListEnum {
    pub leaf: u16,
    pub slot: u16,
    pub val: [u8; LIST_VAL_BYTES],
}

/// Exact C ABI layout of `SiftScopeListMeasure` (848 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftScopeListMeasure {
    pub parent_leaf: u16,
    pub val_leaf: u16,
    pub avg_slot: u16,
    pub cnt_slot: u16,
    pub has_bins: u8,
    pub nenums: u8,
    pub pad: [u8; 2],
    pub enum_complete_mask: u32,
    pub bin_cut: [f64; 2],
    pub enums: [CSiftScopeListEnum; 12],
}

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
    // SAFETY: `raw` has space for `src.len()` elements of `T`.
    unsafe { ptr::copy_nonoverlapping(src.as_ptr(), raw, src.len()) };
    Ok(raw)
}

pub(super) fn alloc_copy_min1<T: Copy>(src: &[T]) -> Result<*mut T, sift_host::SiftError> {
    let raw = host_palloc(src.len().max(1) * size_of::<T>(), false)?.cast::<T>();
    if !src.is_empty() {
        // SAFETY: `raw` has space for `src.len()` elements of `T`.
        unsafe { ptr::copy_nonoverlapping(src.as_ptr(), raw, src.len()) };
    }
    Ok(raw)
}

/* ---- 1. lineage_handoff.c FFI ---- */

/// Host-allocated copies of the arrays of a legacy partmap handoff plan.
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

/// Computes prefix element offsets `eoff[0..=nr]` in safe Rust.
///
/// # Safety
/// `lens`, `len_null` (for `nr`) and `eoff_out` (for `nr + 1`) must be valid.
pub(crate) unsafe fn sift_rs_f2b_list_elem_offsets(
    lens: *const i64,
    len_null: *const bool,
    nr: u32,
    eoff_out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: borrows input slices and writes `nr + 1` offsets into `eoff_out`.
        unsafe {
            let ls = opt_slice(lens, nr as usize);
            let nl = opt_slice(len_null, nr as usize);
            let eoff = compute_elem_offsets(ls, nl);
            ptr::copy_nonoverlapping(eoff.as_ptr(), eoff_out, eoff.len());
        }
        Ok(())
    })
}

/* ---- 3. slot.c & dims.c FFI ---- */

/// Returns power-of-two capacity (`>= 16`) for `SiftGenMap`.
#[unsafe(no_mangle)]
pub extern "C" fn sift_rs_f2b_gen_map_cap(expected: u32) -> u32 {
    gen_map_capacity(expected)
}

/// Inserts into `SiftGenMap`, returning probe step count.
///
/// # Safety
/// `gens` and `vals` must be valid for `mask + 1` elements.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f2b_gen_map_put(
    gens: *mut u64,
    vals: *mut u32,
    mask: u32,
    gen_val: u64,
    val: u32,
) -> u32 {
    let cap = (mask as usize) + 1;
    // SAFETY: `gens` and `vals` span `cap` elements.
    let (gs, vs) = unsafe {
        (
            slice::from_raw_parts_mut(gens, cap),
            slice::from_raw_parts_mut(vals, cap),
        )
    };
    gen_map_put(gs, vs, mask, gen_val, val)
}

/// Looks up `gen_val` in `SiftGenMap`.
///
/// # Safety
/// `gens` and `vals` must be valid for `mask + 1` elements; `val_out` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f2b_gen_map_find(
    gens: *const u64,
    vals: *const u32,
    mask: u32,
    gen_val: u64,
    val_out: *mut u32,
) -> bool {
    let cap = (mask as usize) + 1;
    // SAFETY: `gens` and `vals` span `cap` elements.
    let (gs, vs) = unsafe {
        (
            slice::from_raw_parts(gens, cap),
            slice::from_raw_parts(vals, cap),
        )
    };
    if let Some(v) = gen_map_find(gs, vs, mask, gen_val) {
        // SAFETY: `val_out` is valid.
        unsafe { *val_out = v };
        true
    } else {
        false
    }
}

/// Computes the 64-bit exact-column mask and reports whether `phys` is exact.
///
/// # Safety
/// `exc_cols` (for `nexc`) and `mask_out` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f2b_exact_mask(
    exc_cols: *const u32,
    nexc: u32,
    phys: u32,
    mask_out: *mut u64,
) -> bool {
    // SAFETY: `exc_cols` spans `nexc` elements.
    let cols = unsafe { opt_slice(exc_cols, nexc as usize) };
    let (mask, exact) = compute_exact_mask(cols, phys);
    // SAFETY: `mask_out` is valid.
    unsafe { *mask_out = mask };
    exact
}

/// Binary-searches sorted dictionary `(strs, lens)` for `(target, tlen)`.
///
/// # Safety
/// `strs`/`lens` must span `n` entries; `target` must span `tlen` bytes.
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
    // SAFETY: borrows dictionary arrays and target slice for binary search.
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
