//! `ffi_guard!`-protected C-ABI exports backing stateful derived directory,
//! V4 leaf packing, claim scheduling, idle-tail relocation, and refresh logic
//! in `src/col/f2/derived/*.c` via `#![forbid(unsafe_code)]` `sift-f2-derived`.

use core::ffi::c_int;
use core::mem::size_of;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_derived::dir_codec::{
    TailExtent, batch_tail_meta_need, check_v3_branch, claim_worker_cap, compute_tree_shape_levels,
    compute_unchanged_source_gens, fence_compare, filter_retained_previous_gens,
    least_loaded_worker, next_tail_shrink_cut, part_hi_block, plan_split_claims,
    summarize_v3_branch, take_tail_extents, v3_branch_bsearch,
};
use sift_f2_derived::record::DerivedRecord;
use sift_f2_wire::epoch_wire::{
    DerivedBranchEntry as WireBranchEntry, SiftDerivedEpoch as WireEpoch,
};
use sift_host::SiftError;

use crate::ffi_guard;
use crate::guard::{opt_slice, opt_slice_mut};

use super::derived_abi::{DerivedBranchEntry, SiftDerivedRecord};
use super::derived_epochs::SiftDerivedEpoch;

/// C-ABI mirror of `SiftExtent` in `src/core/f2/extent.h` (8 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftExtentC {
    pub start: u32,
    pub nblocks: u32,
}

const _: () = assert!(size_of::<SiftExtentC>() == 8);

/// C-ABI output for one split claim (`plan_split_claims`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftSplitClaimC {
    pub owner: c_int,
    pub first: u32,
    pub end: u32,
}

#[inline]
pub(super) fn to_wire_branch(b: DerivedBranchEntry) -> WireBranchEntry {
    WireBranchEntry {
        max_src_gen: b.max_src_gen,
        max_subkey: b.max_subkey,
        child_blk: b.child_blk,
        subtree_records: b.subtree_records,
    }
}

pub(super) fn decode_c_record(rec: &SiftDerivedRecord) -> Result<DerivedRecord, SiftError> {
    // SAFETY: `SiftDerivedRecord` is a 384-byte `#[repr(C)]` POD matching wire layout.
    let bytes = unsafe {
        opt_slice(
            core::ptr::from_ref(rec).cast::<u8>(),
            DerivedRecord::WIRE_SIZE,
        )
    };
    DerivedRecord::decode(bytes)
}

fn corrupt_err(msg: &str) -> SiftError {
    SiftError::CorruptIndex {
        msg: msg.to_owned(),
        detail: String::new(),
    }
}

/// Computes derived directory tree levels and offsets (`sift_derived_tree_shape_levels`).
///
/// # Safety
/// `count` and `offset` cover `max_levels` entries; `levels_out`, `npages_out`, `err` valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_derived_tree_shape_levels(
    fan: c_int,
    max_levels: c_int,
    leaves: c_int,
    count: *mut c_int,
    offset: *mut c_int,
    levels_out: *mut c_int,
    npages_out: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let ml = max_levels.max(0) as usize;
        let (cnt, off, levels, npages) = compute_tree_shape_levels(fan, ml, leaves)?;
        // SAFETY: `count` and `offset` cover `ml` writable elements; outputs writable.
        unsafe {
            opt_slice_mut(count, ml).copy_from_slice(&cnt);
            opt_slice_mut(offset, ml).copy_from_slice(&off);
            if let Some(l) = levels_out.as_mut() {
                *l = levels;
            }
            if let Some(np) = npages_out.as_mut() {
                *np = npages;
            }
        }
        Ok(())
    })
}

/// Validates a V3/V4 directory branch separator array (`sift_derived_v3_check_branch`).
///
/// # Safety
/// `entries` covers `n` elements when `n > 0`; `err` is valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_derived_v3_check_branch(
    entries: *const DerivedBranchEntry,
    n: c_int,
    is_root: bool,
    total_records: c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let nu = n.max(0) as usize;
        // SAFETY: `entries` holds `nu` readable elements.
        let raw = unsafe { opt_slice(entries, nu) };
        let wire: Vec<WireBranchEntry> = raw.iter().copied().map(to_wire_branch).collect();
        check_v3_branch(&wire, is_root, total_records).map_err(corrupt_err)
    })
}

/// Summarizes `children[..n]` into a parent `DerivedBranchEntry` (`sift_derived_v3_branch_summary`).
///
/// # Safety
/// `children` covers `n` elements; `out` and `err` are valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_derived_v3_branch_summary(
    children: *const DerivedBranchEntry,
    n: c_int,
    blk: u32,
    out: *mut DerivedBranchEntry,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let nu = n.max(0) as usize;
        // SAFETY: `children` covers `nu` entries; `out` is writable.
        let (raw, o) = unsafe { (opt_slice(children, nu), &mut *out) };
        let wire: Vec<WireBranchEntry> = raw.iter().copied().map(to_wire_branch).collect();
        let s = summarize_v3_branch(&wire, blk);
        *o = DerivedBranchEntry {
            max_src_gen: s.max_src_gen,
            max_subkey: s.max_subkey,
            child_blk: s.child_blk,
            subtree_records: s.subtree_records,
        };
        Ok(())
    })
}

/// Binary searches `entries[..n]` for `(src_gen, granule)`, writing index or `-1` into `out_idx`.
///
/// # Safety
/// `entries` covers `n` elements; `out_idx` and `err` are valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_derived_v3_branch_bsearch(
    entries: *const DerivedBranchEntry,
    n: c_int,
    src_gen: u64,
    granule: u32,
    out_idx: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let nu = n.max(0) as usize;
        // SAFETY: `entries` holds `nu` elements; `out_idx` is writable.
        let (raw, o) = unsafe { (opt_slice(entries, nu), &mut *out_idx) };
        let wire: Vec<WireBranchEntry> = raw.iter().copied().map(to_wire_branch).collect();
        *o = v3_branch_bsearch(&wire, src_gen, granule).map_or(-1, |idx| idx as c_int);
        Ok(())
    })
}

/// Compares `(src_gen, granule)` against a cached leaf fence (`fence_compare`).
///
/// # Safety
/// `out_cmp` and `err` must be valid.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_derived_fence_compare(
    first_gen: u64,
    first_gran: u32,
    last_gen: u64,
    last_end: u64,
    src_gen: u64,
    granule: u32,
    out_cmp: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `out_cmp` is writable.
        unsafe {
            *out_cmp = fence_compare(first_gen, first_gran, last_gen, last_end, src_gen, granule);
        }
        Ok(())
    })
}

/// Returns the index of the least-loaded worker (`least_loaded` in `schedule.c`).
///
/// # Safety
/// `loads` covers `n` elements; `out_idx` and `err` are valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_derived_least_loaded(
    loads: *const u64,
    n: c_int,
    out_idx: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `loads` covers `n` elements; `out_idx` is writable.
        let (sl, o) = unsafe { (opt_slice(loads, n.max(0) as usize), &mut *out_idx) };
        *o = least_loaded_worker(sl) as c_int;
        Ok(())
    })
}

/// Computes the worker load cap for claim scheduling (`dispatch` in `schedule.c`).
///
/// # Safety
/// `out_cap` and `err` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_derived_claim_worker_cap(
    total_granules: u64,
    participants: c_int,
    out_cap: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `out_cap` is writable.
        unsafe {
            *out_cap = claim_worker_cap(total_granules, participants.max(0) as usize);
        }
        Ok(())
    })
}

/// Splits `ng` granules across `loads[..participants]`, updating `loads` and emitting claims.
///
/// # Safety
/// `loads` covers `participants` elements; `out_claims` covers `participants` elements; `out_n`, `err` valid.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_derived_plan_split_claims(
    ng: u32,
    loads: *mut u64,
    participants: c_int,
    cap: u64,
    split_remaining: u64,
    out_claims: *mut SiftSplitClaimC,
    out_n: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let np = participants.max(0) as usize;
        // SAFETY: `loads` and `out_claims` cover `np` writable entries; `out_n` writable.
        let (load_sl, claim_sl, on) = unsafe {
            (
                opt_slice_mut(loads, np),
                opt_slice_mut(out_claims, np),
                &mut *out_n,
            )
        };
        let planned = plan_split_claims(ng, load_sl, cap, split_remaining);
        let n = planned.len().min(claim_sl.len());
        for (dst, src) in claim_sl[..n].iter_mut().zip(planned.iter()) {
            *dst = SiftSplitClaimC {
                owner: src.owner as c_int,
                first: src.first,
                end: src.end,
            };
        }
        *on = n as c_int;
        Ok(())
    })
}

/// Slices `want` blocks sequentially from `to[..nto]` (`sift_derived_tail_take_extents`).
///
/// # Safety
/// `to` covers `nto` entries; `out` covers `out_cap` entries; pointers are valid.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_derived_tail_take_extents(
    to: *const SiftExtentC,
    nto: c_int,
    to_at: *mut c_int,
    to_used: *mut u32,
    want: u64,
    out: *mut SiftExtentC,
    out_cap: c_int,
    pnto: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: pointers are valid per caller contract.
        let (to_sl, at_ref, used_ref, out_sl, pnto_ref) = unsafe {
            (
                opt_slice(to, nto.max(0) as usize),
                &mut *to_at,
                &mut *to_used,
                opt_slice_mut(out, out_cap.max(0) as usize),
                &mut *pnto,
            )
        };
        let safe_to: Vec<TailExtent> = to_sl
            .iter()
            .map(|e| TailExtent {
                start: e.start,
                nblocks: e.nblocks,
            })
            .collect();
        let mut at = (*at_ref).max(0) as usize;
        let taken = take_tail_extents(&safe_to, &mut at, used_ref, want);
        *at_ref = at as c_int;
        let n = taken.len().min(out_sl.len());
        for (dst, src) in out_sl[..n].iter_mut().zip(taken.iter()) {
            *dst = SiftExtentC {
                start: src.start,
                nblocks: src.nblocks,
            };
        }
        *pnto_ref = n as c_int;
        Ok(())
    })
}

/// Computes the highest exclusive block of a part (`sift_derived_part_hi_block`).
///
/// # Safety
/// `extlist_pages` covers `nextlist_pages` entries when non-null; `out_hi`, `err` valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_derived_part_hi_block(
    header_blk: u32,
    stream_hi: u32,
    extlist_pages: *const u32,
    nextlist_pages: c_int,
    out_hi: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `extlist_pages` holds `nextlist_pages` entries; `out_hi` writable.
        let (pages, o) = unsafe {
            (
                opt_slice(extlist_pages, nextlist_pages.max(0) as usize),
                &mut *out_hi,
            )
        };
        *o = part_hi_block(header_blk, stream_hi, pages);
        Ok(())
    })
}

/// Computes metadata page requirement for tail relocation (`batch_meta_need` in `idle_tail.c`).
///
/// # Safety
/// Input arrays cover `nparts` elements when `nparts > 0`; `out_meta`, `err` valid.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_derived_batch_meta_need(
    total_extents: *const u32,
    extents_off: *const u32,
    inline_meta_len: *const u32,
    nparts: c_int,
    dir_meta: u32,
    nto: u32,
    page_payload: u32,
    extent_size: u32,
    extlist_cap: u32,
    out_meta: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let np = nparts.max(0) as usize;
        // SAFETY: input arrays cover `np` elements; `out_meta` writable.
        let (te, eo, im, om) = unsafe {
            (
                opt_slice(total_extents, np),
                opt_slice(extents_off, np),
                opt_slice(inline_meta_len, np),
                &mut *out_meta,
            )
        };
        *om = batch_tail_meta_need(
            te,
            eo,
            im,
            dir_meta,
            nto,
            page_payload,
            extent_size,
            extlist_cap,
        );
        Ok(())
    })
}

/// Computes the next shrunk cut block during idle-tail relocation (`idle_tail.c`).
///
/// # Safety
/// `out_cut`, `out_cont`, `err` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_derived_next_tail_cut(
    cut: u32,
    span_cut: u32,
    hw: u32,
    min_blocks: u32,
    out_cut: *mut u32,
    out_cont: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `out_cut` and `out_cont` are writable.
        let (oc, ok) = unsafe { (&mut *out_cut, &mut *out_cont) };
        match next_tail_shrink_cut(cut, span_cut, hw, min_blocks) {
            Some(next) => {
                *oc = next;
                *ok = true;
            }
            None => {
                *ok = false;
            }
        }
        Ok(())
    })
}

/// Computes unchanged source generations by comparing sorted `previous` and `fresh` epochs (`refresh.c`).
///
/// # Safety
/// Input arrays cover their lengths; `out_gens` covers `nfresh` entries; `out_n`, `err` valid.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_derived_unchanged_sources(
    previous: *const SiftDerivedEpoch,
    nprev: u32,
    fresh: *const SiftDerivedEpoch,
    nfresh: u32,
    cd_part_ids: *const u32,
    ncd_parts: c_int,
    out_gens: *mut u64,
    out_n: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: input/output arrays match provided lengths per caller contract.
        let (prev_c, fresh_c, cd_sl, out_sl, on) = unsafe {
            (
                opt_slice(previous, nprev as usize),
                opt_slice(fresh, nfresh as usize),
                opt_slice(cd_part_ids, ncd_parts.max(0) as usize),
                opt_slice_mut(out_gens, nfresh as usize),
                &mut *out_n,
            )
        };
        let to_wire = |e: &SiftDerivedEpoch| WireEpoch {
            src_gen: e.src_gen,
            dv_gen: e.dv_gen,
            ndead: e.ndead,
            part_id: e.part_id,
            settled: e.settled,
        };
        let prev_w: Vec<WireEpoch> = prev_c.iter().map(to_wire).collect();
        let fresh_w: Vec<WireEpoch> = fresh_c.iter().map(to_wire).collect();
        let kept = compute_unchanged_source_gens(&prev_w, &fresh_w, cd_sl);
        let n = kept.len().min(out_sl.len());
        out_sl[..n].copy_from_slice(&kept[..n]);
        *on = n as u32;
        Ok(())
    })
}

/// Filters `previous_gens` to indices that should be retained (`ledger_retain.c`).
///
/// # Safety
/// Input arrays cover their counts; `out_indices` covers `nprev` entries; `out_n`, `err` valid.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_derived_filter_retained(
    current_gens: *const u64,
    ncur: c_int,
    previous_gens: *const u64,
    nprev: c_int,
    retain_gens: *const u64,
    nretain: c_int,
    synthetic_base: u64,
    out_indices: *mut c_int,
    out_n: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let np = nprev.max(0) as usize;
        // SAFETY: input/output slices match caller-provided counts.
        let (cur, prev, ret, out, on) = unsafe {
            (
                opt_slice(current_gens, ncur.max(0) as usize),
                opt_slice(previous_gens, np),
                opt_slice(retain_gens, nretain.max(0) as usize),
                opt_slice_mut(out_indices, np),
                &mut *out_n,
            )
        };
        let kept = filter_retained_previous_gens(cur, prev, ret, synthetic_base);
        let n = kept.len().min(out.len());
        for (dst, &idx) in out[..n].iter_mut().zip(kept.iter()) {
            *dst = idx as c_int;
        }
        *on = n as c_int;
        Ok(())
    })
}
