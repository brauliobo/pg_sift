//! C-ABI FFI exports for `src/col/f2/ttl.h` (TTL classification, cut selection,
//! commit planning, and delete-pending expiry), backed by `sift_f2_tier::policy`
//! and replacing `src/col/f2/ttl.c`.

use core::{ptr, slice};
use sift_abi::format::{SIFT_PART_FLAG_HAS_TIME0, SIFT_PART_FLAG_HAS_TIME1};

use sift_f2_tier::policy::{PartMeta, TtlVerdict, classify_ttl, plan_ttl};
#[cfg(feature = "host-pg")]
use sift_f2_tier::policy::{ttl_cut_gens, ttl_due_deletes};
#[cfg(feature = "host-pg")]
use sift_f2_tier::wire::TierPartRef;

use crate::f2::storage::common::{host_palloc, host_pfree};
#[cfg(feature = "host-pg")]
use crate::f2::storage::tier::obj::SiftTierPartRefC;

pub const SIFT_TTL_KEEP: i32 = 0;
pub use crate::f2::storage::abi::{SIFT_TTL_EXPIRED, SIFT_TTL_PARTIAL};
pub const SIFT_TTL_NO_BOUNDS: i32 = 3;

/// C-ABI mirror of `SiftPartDesc` (312 bytes) matching `src/core/f2/manifest/manifest.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftPartDescC {
    pub part_gen: u64,
    pub level: u8,
    pub ext_flags: u8,
    pub flags: u16,
    pub header_blk: u32,
    pub dv_blk: u32,
    pub dv_nblocks: u32,
    pub dv_gen: u64,
    pub min_xid: u64,
    pub max_xid: u64,
    pub dv_max_xid: u64,
    pub nrows: u64,
    pub ndead: u64,
    pub nbytes: u64,
    pub key_lo: [u8; 40],
    pub key_hi: [u8; 40],
    pub time_min: [i64; 2],
    pub time_max: [i64; 2],
    pub tid_min: u64,
    pub tid_max: u64,
    pub col_delta_blk: u32,
    pub col_delta_nblocks: u32,
    pub col_delta_gen: u64,
    pub ngranules: u32,
    pub section_flags: u32,
    pub dv_nrows: u64,
    pub _tail: [u8; 72],
}

const _: () = assert!(core::mem::size_of::<SiftPartDescC>() == 312);

/// C-ABI mirror of `SiftTtlPlan` in `src/col/f2/ttl.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftTtlPlanC {
    pub drop_gens: *mut u64,
    pub ndrop: i32,
    pub mark_gens: *mut u64,
    pub nmark: i32,
    pub unmark_gens: *mut u64,
    pub nunmark: i32,
    pub npartial: i32,
    pub nkeep: i32,
}

fn desc_to_part_meta(d: &SiftPartDescC, slot: i32) -> PartMeta {
    let slot_idx = if slot == 1 { 1usize } else { 0usize };
    let flag_bit = if slot_idx == 1 {
        SIFT_PART_FLAG_HAS_TIME1
    } else {
        SIFT_PART_FLAG_HAS_TIME0
    };
    let tmin = d.time_min[slot_idx];
    let tmax = d.time_max[slot_idx];
    let has_time = (d.flags & (flag_bit as u16)) != 0 && tmin <= tmax;
    PartMeta {
        part_gen: d.part_gen,
        part_id: 0,
        level: d.level,
        flags: u32::from(d.flags),
        ext_flags: d.ext_flags,
        has_dv: d.dv_blk != u32::MAX,
        has_local_header: d.header_blk != u32::MAX,
        has_time,
        time_min: tmin,
        time_max: tmax,
        max_xid: d.max_xid,
        byte_len: d.nbytes,
        recent_hits: 0,
    }
}

fn verdict_to_c(v: TtlVerdict) -> i32 {
    match v {
        TtlVerdict::Keep => SIFT_TTL_KEEP,
        TtlVerdict::Partial => SIFT_TTL_PARTIAL,
        TtlVerdict::Expired => SIFT_TTL_EXPIRED,
        TtlVerdict::NoBounds => SIFT_TTL_NO_BOUNDS,
    }
}

/// # Safety
/// `d` must point to a valid `SiftPartDescC`.
pub unsafe fn sift_ttl_classify(d: *const SiftPartDescC, slot: i32, cutoff: i64) -> i32 {
    if d.is_null() {
        return SIFT_TTL_NO_BOUNDS;
    }
    // SAFETY: `d` is valid.
    let meta = desc_to_part_meta(unsafe { &*d }, slot);
    verdict_to_c(classify_ttl(&meta, cutoff))
}

/// # Safety
/// `parts` must hold `n` valid entries when `n > 0`; `gens` must hold `n` writable u64s.
#[cfg(feature = "host-pg")]
pub(crate) unsafe fn sift_ttl_cut_gens(
    parts: *const SiftPartDescC,
    n: i32,
    slot: i32,
    cutoff: i64,
    horizon: u64,
    gens: *mut u64,
) -> i32 {
    if n <= 0 || parts.is_null() || gens.is_null() {
        return 0;
    }
    // SAFETY: `parts` holds `n` valid entries.
    let slice_p = unsafe { slice::from_raw_parts(parts, n as usize) };
    let metas: Vec<PartMeta> = slice_p.iter().map(|d| desc_to_part_meta(d, slot)).collect();
    let out_gens = ttl_cut_gens(&metas, cutoff, horizon);
    // SAFETY: `gens` has room for `n >= out_gens.len()` u64s.
    unsafe {
        ptr::copy_nonoverlapping(out_gens.as_ptr(), gens, out_gens.len());
    }
    out_gens.len() as i32
}

unsafe fn alloc_gens_buf(cap: usize, vals: &[u64]) -> *mut u64 {
    // SAFETY: allocates `cap` u64 slots in `CurrentMemoryContext`.
    let dst = unsafe { host_palloc(cap * 8, false) }.cast::<u64>();
    if !vals.is_empty() && !dst.is_null() {
        // SAFETY: `vals.len() <= cap`.
        unsafe { ptr::copy_nonoverlapping(vals.as_ptr(), dst, vals.len()) };
    }
    dst
}

/// # Safety
/// `parts` must hold `n` valid entries when `n > 0`.
pub unsafe fn sift_ttl_plan(
    parts: *const SiftPartDescC,
    n: i32,
    slot: i32,
    cutoff: i64,
    horizon: u64,
) -> *mut SiftTtlPlanC {
    let count = n.max(0) as usize;
    let metas: Vec<PartMeta> = if count == 0 || parts.is_null() {
        Vec::new()
    } else {
        // SAFETY: `parts` holds `count` valid entries.
        unsafe { slice::from_raw_parts(parts, count) }
            .iter()
            .map(|d| desc_to_part_meta(d, slot))
            .collect()
    };
    let plan = plan_ttl(&metas, cutoff, horizon);
    let cap = count.max(1);
    // SAFETY: allocates `SiftTtlPlanC` and arrays in `CurrentMemoryContext`.
    unsafe {
        let p = host_palloc(core::mem::size_of::<SiftTtlPlanC>(), true).cast::<SiftTtlPlanC>();
        if p.is_null() {
            return ptr::null_mut();
        }
        ptr::write(
            p,
            SiftTtlPlanC {
                drop_gens: alloc_gens_buf(cap, &plan.drop_gens),
                ndrop: plan.drop_gens.len() as i32,
                mark_gens: alloc_gens_buf(cap, &plan.mark_gens),
                nmark: plan.mark_gens.len() as i32,
                unmark_gens: alloc_gens_buf(cap, &plan.unmark_gens),
                nunmark: plan.unmark_gens.len() as i32,
                npartial: plan.npartial as i32,
                nkeep: plan.nkeep as i32,
            },
        );
        p
    }
}

/// # Safety
/// `plan` must be a valid pointer returned by `sift_ttl_plan`.
pub unsafe fn sift_ttl_plan_free(plan: *mut SiftTtlPlanC) {
    if plan.is_null() {
        return;
    }
    // SAFETY: frees host allocations owned by `plan`.
    unsafe {
        host_pfree((*plan).drop_gens.cast());
        host_pfree((*plan).mark_gens.cast());
        host_pfree((*plan).unmark_gens.cast());
        host_pfree(plan.cast());
    }
}

/// # Safety
/// `refs` must hold `n` valid entries when `n > 0`; `gens` must hold `n` writable u64s.
#[cfg(feature = "host-pg")]
pub(crate) unsafe fn sift_ttl_due_deletes(
    refs: *const SiftTierPartRefC,
    n: i32,
    now: i64,
    gens: *mut u64,
) -> i32 {
    if n <= 0 || refs.is_null() || gens.is_null() {
        return 0;
    }
    // SAFETY: `refs` holds `n` valid entries.
    let slice_r = unsafe { slice::from_raw_parts(refs, n as usize) };
    let wire_refs: Vec<TierPartRef> = slice_r
        .iter()
        .copied()
        .map(SiftTierPartRefC::to_wire)
        .collect();
    let due = ttl_due_deletes(&wire_refs, now);
    // SAFETY: `gens` has room for `n >= due.len()` u64s.
    unsafe {
        ptr::copy_nonoverlapping(due.as_ptr(), gens, due.len());
    }
    due.len() as i32
}
