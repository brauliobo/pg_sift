//! Thin C-ABI FFI adapter for impact estimation (`f2b_pg_hooks2.c`) and the input slice budget (`f2b_pg_hooks7.c`).

use sift_f2_scope_store::hooks_exec::{
    ImpactPartInfo, InputSliceSummary, apply_pair_impact, compute_base_impact,
    input_slice_accum_part, plan_input_slice_take,
};

use super::impact_members::CSiftScopeImpactPlan;
use crate::guard::opt_slice;

/// FFI mirror of `ImpactPartInfo`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct ImpactPartInfoC {
    pub part_gen: u64,
    pub ngranules: u32,
    pub dirty_granules: u32,
    pub nrows: u64,
    pub ndead: u64,
    pub nbytes: u64,
    pub has_col_delta: bool,
    pub pad: [u8; 7],
}

/// FFI mirror of `InputSliceSummary`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct InputSliceAccC {
    pub rows: u64,
    pub pages: u64,
    pub max_gen: u64,
    pub granules: u32,
    pub ndistinct_parts: u32,
    pub first_part_id: u64,
    pub last_part_id: u64,
    pub multi_part_ids: bool,
    pub pad: [u8; 7],
}

/// Computes base-part impact metrics into `out` (`f2b_plan_base_impact`).
///
/// # Safety
/// Slices cover declared lengths; `out` is writable.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_rs_f2b_impact_base(
    all_added: *const u64,
    nall: u32,
    dirty_added: *const u64,
    ndirty: u32,
    parts: *const ImpactPartInfoC,
    nparts: u32,
    have_handoff: bool,
    nretired: u32,
    any_col_delta: bool,
    meta_part_dir_len: u64,
    meta_hdr_bytes: u64,
    ledger_first_nbytes: u64,
    out: *mut CSiftScopeImpactPlan,
) {
    // SAFETY: slices bounded by caller counts.
    let (all_sl, dirty_sl, p_sl) = unsafe {
        (
            opt_slice(all_added, nall as usize),
            opt_slice(dirty_added, ndirty as usize),
            opt_slice(parts, nparts as usize),
        )
    };
    let infos: Vec<ImpactPartInfo> = p_sl
        .iter()
        .map(
            |&ImpactPartInfoC {
                 part_gen,
                 ngranules,
                 dirty_granules,
                 nrows,
                 ndead,
                 nbytes,
                 has_col_delta,
                 ..
             }| {
                ImpactPartInfo {
                    part_gen,
                    ngranules,
                    dirty_granules,
                    nrows,
                    ndead,
                    nbytes,
                    has_col_delta,
                }
            },
        )
        .collect();
    let res = compute_base_impact(
        all_sl,
        dirty_sl,
        &infos,
        have_handoff,
        nretired,
        any_col_delta,
        meta_part_dir_len,
        meta_hdr_bytes,
        ledger_first_nbytes,
    );
    // SAFETY: `out` is writable.
    unsafe {
        let o = &mut *out;
        o.dirty_parts += res.dirty_parts;
        o.dirty_granules += res.dirty_granules;
        o.dirty_rows += res.dirty_rows;
        o.est_rewrite_bytes += res.est_rewrite_bytes;
        o.metadata_only_handoff |= res.metadata_only_handoff;
    }
}

/// Applies pair-edit impact onto `out` (`sift_f2b_hook_impact_plan_run`).
///
/// # Safety
/// `out` must be writable.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_rs_f2b_impact_pair(
    out: *mut CSiftScopeImpactPlan,
    kind: u8,
    changed_n: u32,
    ocr_nchunks: u32,
    marked_dirty_chunks: u32,
    marked_est_bytes: u64,
    ndirty_keys: u32,
    meta_nkeys: u32,
    total_linked_rows: u64,
    total_derived_bytes: u64,
) {
    // SAFETY: `out` is valid and writable.
    unsafe {
        let o = &mut *out;
        o.pairs_dirty = true;
        o.metadata_only_handoff = false;
        if kind != 0 {
            o.changed_members = changed_n;
        }
        let (tc, dc, dg, dr, eb) = apply_pair_impact(
            o.dirty_granules,
            o.dirty_rows,
            o.est_rewrite_bytes,
            kind,
            changed_n,
            ocr_nchunks,
            marked_dirty_chunks,
            marked_est_bytes,
            ndirty_keys,
            meta_nkeys,
            total_linked_rows,
            total_derived_bytes,
        );
        if tc > 0 {
            o.total_chunks = tc;
        }
        o.dirty_chunks = dc;
        o.dirty_granules = dg;
        o.dirty_rows = dr;
        o.est_rewrite_bytes = eb;
    }
}

/// Computes budget slice take count and byte total (`sift_f2b_hook_input_slice_budget_run`).
///
/// # Safety
/// `nbytes` covers `nparts`; `bytes_out` is writable.
pub(crate) unsafe fn sift_rs_f2b_input_slice_take(
    nbytes: *const u64,
    nparts: u32,
    blcksz: u64,
    cap: u64,
    bytes_out: *mut u64,
) -> u32 {
    // SAFETY: `nbytes` covers `nparts`.
    let sl = unsafe { opt_slice(nbytes, nparts as usize) };
    let (take, bytes) = plan_input_slice_take(sl, blcksz, cap);
    // SAFETY: `bytes_out` writable.
    unsafe { *bytes_out = bytes };
    take
}

/// Accumulates one sliced input part into `acc` and returns its base granule offset.
///
/// # Safety
/// `acc` must be valid and writable.
pub(crate) unsafe fn sift_rs_f2b_input_slice_accum(
    acc: *mut InputSliceAccC,
    part_gen: u64,
    nrows: u64,
    nbytes: u64,
    ngranules: u32,
    part_id: u64,
    page_payload: u64,
) -> u32 {
    // SAFETY: `acc` valid and writable.
    let a = unsafe { &mut *acc };
    let mut sum = InputSliceSummary {
        rows: a.rows,
        pages: a.pages,
        max_gen: a.max_gen,
        granules: a.granules,
        first_part_id: a.first_part_id,
        last_part_id: a.last_part_id,
        ndistinct_parts: a.ndistinct_parts,
        multi_part_ids: a.multi_part_ids,
    };
    let base = input_slice_accum_part(
        &mut sum,
        part_gen,
        nrows,
        nbytes,
        ngranules,
        part_id,
        page_payload,
    );
    a.rows = sum.rows;
    a.pages = sum.pages;
    a.max_gen = sum.max_gen;
    a.granules = sum.granules;
    a.first_part_id = sum.first_part_id;
    a.last_part_id = sum.last_part_id;
    a.ndistinct_parts = sum.ndistinct_parts;
    a.multi_part_ids = sum.multi_part_ids;
    base
}
