//! Thin C-ABI FFI adapter for `hooks_exec2.rs` (`f2b_pg_hooks7_ext.c`,
//! `f2b_pg_hooks8b.c`, `f2b_pg_hooks9.c`, `f2b_pg_hooks11.c`, `f2b_pg_hooks12.c`,
//! and `f2b_pg_hooks14.c`).

use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_scope_store::hooks_exec2::{
    AbsorbedCellRec, CowExtentRef, V3ManifestItem, V3PartDirItem, absorb_fresh_dead_rows,
    build_obj_from_meta_flat, classify_readiness_retired, cow_select_unretained_extents,
    cow_validate_root_hdr, diff_absorbed_cells, is_plain_measure_leaf, match_granule_member_batch,
    pair_pages_index_layout, pair_share_scan_stats, plan_v3_partition_scan, sort_dedup_member_keys,
    verify_absorbed_subset,
};

use super::chunk_tree_types::CScopeChunkExtent;
use super::scope_state_ffi::alloc_copy_host;
use crate::ffi_guard;
use crate::guard::{opt_slice, opt_slice_mut};

/// Exact C ABI mirror of `SiftScopeAbsorbedCell` (24 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftScopeAbsorbedCell {
    pub granule: u32,
    pub row: u16,
    pub attnum: i16,
    pub flags: u8,
    pub pad: [u8; 7],
    pub val: i64,
}

/// Exact C ABI mirror of `ScopePartitionV3` (40 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CScopePartitionV3 {
    pub partition_id: u64,
    pub generation_runs_off: u64,
    pub generation_runs_count: u64,
    pub key_directory_off: u64,
    pub key_count: u64,
}

impl From<&CScopePartitionV3> for V3PartDirItem {
    fn from(c: &CScopePartitionV3) -> Self {
        Self {
            partition_id: c.partition_id,
            generation_runs_off: c.generation_runs_off,
            generation_runs_count: c.generation_runs_count,
        }
    }
}

/// Exact C ABI mirror of `SiftScopeMemberKey` (16 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftScopeMemberKey {
    pub member: i64,
    pub key: i64,
}

/// Compact manifest summary passed into `sift_rs_f2b_v3_scan_plan`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct V3ManifestItemC {
    pub part_id: u64,
    pub manifest_gen: u64,
    pub total_rows: u64,
    pub nparts: u32,
    pub at_watermark: bool,
    pub pad: [u8; 3],
}

impl From<&V3ManifestItemC> for V3ManifestItem {
    fn from(c: &V3ManifestItemC) -> Self {
        Self {
            part_id: c.part_id,
            manifest_gen: c.manifest_gen,
            total_rows: c.total_rows,
            nparts: c.nparts,
            at_watermark: c.at_watermark,
        }
    }
}

/// Read batch emitted by `sift_rs_f2b_v3_scan_plan`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct V3ReadBatchC {
    pub runs_off: u64,
    pub runs_cnt: u32,
    pub pad: u32,
}

/// # Safety
/// `items` covers `n` entries.
unsafe fn converted<C, T: for<'a> From<&'a C>>(items: *const C, n: u32) -> Vec<T> {
    // SAFETY: length is the caller's contract.
    let items = unsafe { opt_slice(items, n as usize) };
    items.iter().map(T::from).collect()
}

fn c_to_abs_cell(c: CSiftScopeAbsorbedCell) -> AbsorbedCellRec {
    AbsorbedCellRec {
        granule: c.granule,
        row: c.row,
        attnum: c.attnum,
        flags: c.flags,
        val: c.val,
    }
}

// ---------------------------------------------------------------------------
// 1. Absorb & Delta-Cell Diffing (`f2b_pg_hooks7_ext.c`)
// ---------------------------------------------------------------------------

/// Computes fresh settled dead rows not yet absorbed (`sift_f2b_hook_absorb_run`).
///
/// # Safety
/// Input slices cover declared counts; `out_rows` has capacity `ndg + 1`.
pub(crate) unsafe fn sift_rs_f2b_absorb_fresh_rows(
    dg_rows: *const u16,
    dg_settled: *const bool,
    ndg: u32,
    absorbed_old: *const u16,
    na: u32,
    inject_live: bool,
    out_rows: *mut u16,
) -> u32 {
    // SAFETY: slices bounded by caller counts.
    let (dr, ds, ao) = unsafe {
        (
            opt_slice(dg_rows, ndg as usize),
            opt_slice(dg_settled, ndg as usize),
            opt_slice(absorbed_old, na as usize),
        )
    };
    let fresh = absorb_fresh_dead_rows(dr, ds, ao, inject_live);
    if !fresh.is_empty() {
        // SAFETY: `out_rows` holds at least `fresh.len()` elements.
        unsafe { opt_slice_mut(out_rows, fresh.len()).copy_from_slice(&fresh) };
    }
    fresh.len() as u32
}

/// Verifies sorted `absorbed` rows are a subset of sorted `dg_rows` (`sift_f2b_hook_absorbed_verify_run`).
///
/// # Safety
/// Slices cover declared counts; `bad_row_out` writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f2b_verify_absorbed_subset(
    absorbed: *const u16,
    na: u32,
    dg_rows: *const u16,
    ndg: u32,
    bad_row_out: *mut u16,
) -> bool {
    // SAFETY: slices bounded by caller counts.
    let (ab, dg) = unsafe {
        (
            opt_slice(absorbed, na as usize),
            opt_slice(dg_rows, ndg as usize),
        )
    };
    match verify_absorbed_subset(ab, dg) {
        None => true,
        Some(bad) => {
            // SAFETY: `bad_row_out` writable.
            unsafe { *bad_row_out = bad };
            false
        }
    }
}

/// Diffs old vs new sorted absorbed cell lists (`sift_f2b_hook_absorb_deltas_run`).
///
/// # Safety
/// Slices cover declared counts; output pointers writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f2b_diff_absorbed_cells(
    old_cells: *const CSiftScopeAbsorbedCell,
    nold: u32,
    new_cells: *const CSiftScopeAbsorbedCell,
    nnew: u32,
    moved_out: *mut *mut u64,
    nmoved_out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: slices bounded by caller counts.
        let (oc, nc) = unsafe {
            (
                opt_slice(old_cells, nold as usize),
                opt_slice(new_cells, nnew as usize),
            )
        };
        let ov: Vec<AbsorbedCellRec> = oc.iter().copied().map(c_to_abs_cell).collect();
        let nv: Vec<AbsorbedCellRec> = nc.iter().copied().map(c_to_abs_cell).collect();
        let mv = diff_absorbed_cells(&ov, &nv);
        let ptr_out = if mv.is_empty() {
            ptr::null_mut()
        } else {
            alloc_copy_host(&mv)?
        };
        // SAFETY: output pointers writable.
        unsafe {
            *moved_out = ptr_out;
            *nmoved_out = mv.len() as u32;
        }
        Ok(())
    })
}

/// Checks `f2b_plain_meas` in safe Rust.
///
/// # Safety
/// `ring_leaves` covers `nrings`; `dim_leaves` covers `ndims`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f2b_plain_meas_leaf(
    leaf: i32,
    member_leaf: i32,
    time_leaf: i32,
    excl_leaf: i32,
    ring_leaves: *const i32,
    nrings: u32,
    dim_leaves: *const i32,
    ndims: u32,
) -> bool {
    // SAFETY: slices bounded by caller counts.
    let (rl, dl) = unsafe {
        (
            opt_slice(ring_leaves, nrings as usize),
            opt_slice(dim_leaves, ndims as usize),
        )
    };
    is_plain_measure_leaf(leaf, member_leaf, time_leaf, excl_leaf, rl, dl)
}

// ---------------------------------------------------------------------------
// 2. COW Unretained Extents & Root Validation (`f2b_pg_hooks14.c`)
// ---------------------------------------------------------------------------

fn ext_slice_to_refs(sl: &[CScopeChunkExtent]) -> Vec<CowExtentRef> {
    sl.iter()
        .map(|e| CowExtentRef {
            chunk_gen: e.chunk_gen,
            len: e.len,
            header_blk: e.header_blk,
        })
        .collect()
}

/// Returns indices of unretained extents to release (`sift_f2b_hook_cow_part_blocks_run`).
///
/// # Safety
/// Slices cover declared counts; outputs writable.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_f2b_cow_unretained_extents(
    extents: *const CScopeChunkExtent,
    nextents: u32,
    keep: *const CScopeChunkExtent,
    nkeep: u32,
    owned_only: bool,
    owner_gen: u64,
    part_gen: u64,
    first_gen: u64,
    idx_out: *mut *mut u32,
    nidx_out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: slices bounded by caller counts.
        let (ex, kp) = unsafe {
            (
                opt_slice(extents, nextents as usize),
                opt_slice(keep, nkeep as usize),
            )
        };
        let ev = ext_slice_to_refs(ex);
        let kv = ext_slice_to_refs(kp);
        let drop =
            cow_select_unretained_extents(&ev, &kv, owned_only, owner_gen, part_gen, first_gen);
        let ptr_out = if drop.is_empty() {
            ptr::null_mut()
        } else {
            alloc_copy_host(&drop)?
        };
        // SAFETY: output pointers writable.
        unsafe {
            *idx_out = ptr_out;
            *nidx_out = drop.len() as u32;
        }
        Ok(())
    })
}

/// Validates COW root header fields (`f2b_read_root`).
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub extern "C" fn sift_rs_f2b_cow_validate_root_hdr(
    magic: u32,
    expected_magic: u32,
    nextents: u32,
    min_ext: u32,
    max_ext: u32,
    first_gen: u64,
    owner_gen: u64,
    hdr_bytes: u64,
    ext_bytes: u64,
    sec_len: u64,
) -> u8 {
    cow_validate_root_hdr(
        magic,
        expected_magic,
        nextents,
        min_ext,
        max_ext,
        first_gen,
        owner_gen,
        hdr_bytes,
        ext_bytes,
        sec_len,
    )
}

// ---------------------------------------------------------------------------
// 3. V3 Partition Scan Planning (`f2b_pg_hooks12.c`)
// ---------------------------------------------------------------------------

/// Plans dirty/skipped partitions and run-read batches (`f2b_v3_scan`).
///
/// # Safety
/// All slices cover declared counts; output pointers writable.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_f2b_v3_scan_plan(
    pdirs: *const CScopePartitionV3,
    npd: u32,
    mr: *const V3ManifestItemC,
    nmr: u32,
    force_pids: *const u64,
    nfp: u32,
    l2_only: bool,
    max_part_gen: u64,
    mr_dirty_out: *mut bool,
    batches_out: *mut *mut V3ReadBatchC,
    nbatches_out: *mut u32,
    total_runs_out: *mut u32,
    dirty_parts_out: *mut u32,
    skipped_parts_out: *mut u32,
    dirty_nman_out: *mut u32,
    skipped_rows_out: *mut u64,
    skipped_nparts_out: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: slices bounded by caller counts.
        let (pds, mrs, fp_sl) = unsafe {
            (
                converted::<_, V3PartDirItem>(pdirs, npd),
                converted::<_, V3ManifestItem>(mr, nmr),
                opt_slice(force_pids, nfp as usize),
            )
        };
        let plan = plan_v3_partition_scan(&pds, &mrs, fp_sl, l2_only, max_part_gen);
        let batches: Vec<V3ReadBatchC> = plan
            .read_batches
            .iter()
            .map(|&(off, cnt)| V3ReadBatchC {
                runs_off: off,
                runs_cnt: cnt,
                pad: 0,
            })
            .collect();
        let bptr = if batches.is_empty() {
            ptr::null_mut()
        } else {
            alloc_copy_host(&batches)?
        };
        // SAFETY: outputs writable and sized to `nmr`.
        unsafe {
            if nmr > 0 {
                opt_slice_mut(mr_dirty_out, nmr as usize).copy_from_slice(&plan.mr_dirty);
            }
            *batches_out = bptr;
            *nbatches_out = batches.len() as u32;
            *total_runs_out = plan.total_runs;
            *dirty_parts_out = plan.dirty_parts;
            *skipped_parts_out = plan.skipped_parts;
            *dirty_nman_out = plan.dirty_nman;
            *skipped_rows_out = plan.skipped_rows;
            *skipped_nparts_out = plan.skipped_nparts;
        }
        Ok(())
    })
}

// ---------------------------------------------------------------------------
// 4. Pair-Map Dedup, Flat Object Rebuild & Pair-Pages Layout (`f2b_pg_hooks11.c`)
// ---------------------------------------------------------------------------

/// Sorts and deduplicates `SiftScopeMemberKey` in place (`f2b_patch_with`).
///
/// # Safety
/// `pairs` covers `n` elements.
pub(crate) unsafe fn sift_rs_f2b_sort_dedup_mkeys(pairs: *mut CSiftScopeMemberKey, n: u32) -> u32 {
    if n == 0 || pairs.is_null() {
        return 0;
    }
    // SAFETY: `pairs` covers `n` elements.
    let sl = unsafe { opt_slice_mut(pairs, n as usize) };
    let mut vec: Vec<(i64, i64)> = sl.iter().map(|p| (p.member, p.key)).collect();
    let u = sort_dedup_member_keys(&mut vec);
    for (i, &(m, k)) in vec[..u].iter().enumerate() {
        sl[i] = CSiftScopeMemberKey { member: m, key: k };
    }
    u as u32
}

/// Builds flat `(member, key)` buffer for `f2b_obj_from_meta`.
///
/// # Safety
/// Input slices cover declared counts; `flat_out` holds `live_npairs + nold_pairs`.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_f2b_obj_from_meta_flat(
    live_members: *const i64,
    nmembers: u32,
    live_offsets: *const u64,
    live_ords: *const u32,
    npairs: u64,
    live_keys: *const i64,
    nkeys: u32,
    changed_sorted: *const i64,
    nchanged: u32,
    old_pairs: *const CSiftScopeMemberKey,
    nold_pairs: u32,
    flat_out: *mut CSiftScopeMemberKey,
) -> u64 {
    // SAFETY: slices bounded by caller counts.
    let (lm, lo, lord, lk, ch, op) = unsafe {
        (
            opt_slice(live_members, nmembers as usize),
            opt_slice(live_offsets, nmembers as usize + 1),
            opt_slice(live_ords, npairs as usize),
            opt_slice(live_keys, nkeys as usize),
            opt_slice(changed_sorted, nchanged as usize),
            opt_slice(old_pairs, nold_pairs as usize),
        )
    };
    let op_t: Vec<(i64, i64)> = op.iter().map(|p| (p.member, p.key)).collect();
    let flat = build_obj_from_meta_flat(lm, lo, lord, lk, ch, &op_t);
    if !flat.is_empty() {
        // SAFETY: `flat_out` allocated for `npairs + nold_pairs >= flat.len()`.
        let dst = unsafe { opt_slice_mut(flat_out, flat.len()) };
        for (i, &(m, k)) in flat.iter().enumerate() {
            dst[i] = CSiftScopeMemberKey { member: m, key: k };
        }
    }
    flat.len() as u64
}

/// Computes B-tree fence levels for `F2bPPages` (`f2b_pil`).
///
/// # Safety
/// `cnt_out` and `base_out` cover 5 elements; `top_out` writable.
pub(crate) unsafe fn sift_rs_f2b_pair_pages_layout(
    nmembers: u32,
    fan: u32,
    top_out: *mut i32,
    cnt_out: *mut u32,
    base_out: *mut u64,
) {
    let (top, cnt, base) = pair_pages_index_layout(nmembers, fan);
    // SAFETY: output buffers sized to 5.
    unsafe {
        *top_out = top;
        opt_slice_mut(cnt_out, 5).copy_from_slice(&cnt);
        opt_slice_mut(base_out, 5).copy_from_slice(&base);
    }
}

/// Scans `offsets`/`ords` for `nsingle` and `repeat` (`sift_f2b_hook_pair_share_run`).
///
/// # Safety
/// `offsets` covers `nmembers + 1`; `ords` covers `npairs`; outputs writable.
pub(crate) unsafe fn sift_rs_f2b_pair_share_stats(
    offsets: *const u64,
    nmembers: u32,
    ords: *const u32,
    npairs: u64,
    nsingle_out: *mut u32,
    repeat_out: *mut bool,
) {
    // SAFETY: slices bounded by caller counts.
    let (off, ord) = unsafe {
        (
            opt_slice(offsets, nmembers as usize + 1),
            opt_slice(ords, npairs as usize),
        )
    };
    let (ns, rep) = pair_share_scan_stats(off, ord);
    // SAFETY: outputs writable.
    unsafe {
        *nsingle_out = ns;
        *repeat_out = rep;
    }
}

// ---------------------------------------------------------------------------
// 5. Entity-Batch Member Matching (`f2b_pg_hooks8b.c`)
// ---------------------------------------------------------------------------

/// Filters granule rows matching a batch of member IDs (`sift_f2b_hook_members_cubes_batch_run`).
///
/// # Safety
/// Input slices cover declared counts; outputs hold `nrows`.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_f2b_match_member_batch(
    members_query: *const i64,
    nquery: u32,
    r_member: *const i64,
    r_member_null: *const u8,
    r_excluded: *const u8,
    nrows: u32,
    gone_sorted: *const u16,
    ngone: u32,
    sm_out: *mut i64,
    rw_out: *mut u16,
    ow_out: *mut u16,
) -> u32 {
    let nr = nrows as usize;
    // SAFETY: slices bounded by caller counts.
    let (mq, rm, rmn, rex, gn) = unsafe {
        (
            opt_slice(members_query, nquery as usize),
            opt_slice(r_member, nr),
            opt_slice(r_member_null, nr),
            if r_excluded.is_null() {
                None
            } else {
                Some(opt_slice(r_excluded, nr))
            },
            opt_slice(gone_sorted, ngone as usize),
        )
    };
    let (sm, rw, ow) = match_granule_member_batch(mq, rm, rmn, rex, gn);
    if !sm.is_empty() {
        // SAFETY: output buffers sized to `nrows >= sm.len()`.
        unsafe {
            opt_slice_mut(sm_out, sm.len()).copy_from_slice(&sm);
            opt_slice_mut(rw_out, rw.len()).copy_from_slice(&rw);
            opt_slice_mut(ow_out, ow.len()).copy_from_slice(&ow);
        }
    }
    sm.len() as u32
}

// ---------------------------------------------------------------------------
// 6. Readiness Retired Classification & Tail COW-Dir Patch (`f2b_pg_hooks9.c`)
// ---------------------------------------------------------------------------

/// Extracts retired generations and checks if bridge coverage is needed
/// (`sift_f2b_hook_readiness_eval_uncached`).
///
/// # Safety
/// Slices cover declared counts; `ret_out` holds `nmeta`.
pub(crate) unsafe fn sift_rs_f2b_readiness_retired(
    live_gens: *const u64,
    nlive: u32,
    meta_gens: *const u64,
    nmeta: u32,
    npartitions: i32,
    ret_out: *mut u64,
    nret_out: *mut u32,
) -> bool {
    // SAFETY: slices bounded by caller counts.
    let (lg, mg) = unsafe {
        (
            opt_slice(live_gens, nlive as usize),
            opt_slice(meta_gens, nmeta as usize),
        )
    };
    let (ret, need) = classify_readiness_retired(lg, mg, npartitions);
    // SAFETY: outputs writable and `ret_out` sized to `nmeta >= ret.len()`.
    unsafe {
        if !ret.is_empty() {
            opt_slice_mut(ret_out, ret.len()).copy_from_slice(&ret);
        }
        *nret_out = ret.len() as u32;
    }
    need
}
