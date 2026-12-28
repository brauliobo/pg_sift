use crate::guard::{opt_slice, opt_slice_mut};
use crate::preagg::derived::abi::{DerivedBranchEntry, SiftDerivedRecord};
use crate::preagg::derived::epochs::SiftDerivedEpoch;
use core::ffi::c_int;
use core::mem::size_of;
use sift_f2_derived::dir_codec::{
    BatchTailMetaNeedArgs, TailExtent, batch_tail_meta_need, claim_worker_cap,
    compute_tree_shape_levels, compute_unchanged_source_gens, fence_compare,
    filter_retained_previous_gens, least_loaded_worker, next_tail_shrink_cut, part_hi_block,
    plan_split_claims, take_tail_extents, v3_branch_bsearch,
};
use sift_f2_derived::record::DerivedRecord;
pub use sift_f2_part::extlist::SiftExtent as SiftExtentC;
use sift_f2_wire::epoch_wire::{
    DerivedBranchEntry as WireBranchEntry, SiftDerivedEpoch as WireEpoch,
};
use sift_host::SiftError;
const _: () = assert!(size_of::<SiftExtentC>() == 8);
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftSplitClaimC {
    pub owner: c_int,
    pub first: u32,
    pub end: u32,
}
#[inline]
pub(crate) fn to_wire_branch(b: DerivedBranchEntry) -> WireBranchEntry {
    WireBranchEntry {
        max_src_gen: b.max_src_gen,
        max_subkey: b.max_subkey,
        child_blk: b.child_blk,
        subtree_records: b.subtree_records,
    }
}
pub(crate) fn decode_c_record(rec: &SiftDerivedRecord) -> Result<DerivedRecord, SiftError> {
    let bytes = unsafe {
        opt_slice(
            core::ptr::from_ref(rec).cast::<u8>(),
            DerivedRecord::WIRE_SIZE,
        )
    };
    DerivedRecord::decode(bytes)
}
pub(crate) unsafe fn sift_rs_derived_tree_shape_levels(
    fan: c_int,
    max_levels: c_int,
    leaves: c_int,
    count: *mut c_int,
    offset: *mut c_int,
    levels_out: *mut c_int,
    npages_out: *mut c_int,
) -> Result<(), sift_host::SiftError> {
    let ml = max_levels.max(0) as usize;
    let (cnt, off, levels, npages) = compute_tree_shape_levels(fan, ml, leaves)?;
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
}
pub(crate) fn sift_rs_derived_v3_branch_bsearch(
    entries: &[DerivedBranchEntry],
    n: c_int,
    src_gen: u64,
    granule: u32,
    out_idx: &mut c_int,
) -> Result<(), sift_host::SiftError> {
    let _nu = n.max(0) as usize;
    let (raw, o) = (entries, &mut *out_idx);
    let wire: Vec<WireBranchEntry> = raw.iter().copied().map(to_wire_branch).collect();
    *o = v3_branch_bsearch(&wire, src_gen, granule).map_or(-1, |idx| idx as i32);
    Ok(())
}
pub(crate) fn sift_rs_derived_fence_compare(
    first_gen: u64,
    first_gran: u32,
    last_gen: u64,
    last_end: u64,
    src_gen: u64,
    granule: u32,
    out_cmp: &mut c_int,
) -> Result<(), sift_host::SiftError> {
    *out_cmp = fence_compare(first_gen, first_gran, last_gen, last_end, src_gen, granule);
    Ok(())
}
pub(crate) fn sift_rs_derived_least_loaded(
    loads: &[u64],

    out_idx: &mut c_int,
) -> Result<(), sift_host::SiftError> {
    let (sl, o) = (loads, &mut *out_idx);
    *o = least_loaded_worker(sl) as i32;
    Ok(())
}
pub(crate) fn sift_rs_derived_claim_worker_cap(
    total_granules: u64,
    participants: c_int,
    out_cap: &mut u64,
) -> Result<(), sift_host::SiftError> {
    *out_cap = claim_worker_cap(total_granules, participants.max(0) as usize);
    Ok(())
}
pub(crate) fn sift_rs_derived_plan_split_claims(
    ng: u32,
    loads: &mut [u64],
    participants: c_int,
    cap: u64,
    split_remaining: u64,
    out_claims: &mut [SiftSplitClaimC],
    out_n: &mut c_int,
) -> Result<(), sift_host::SiftError> {
    let _np = participants.max(0) as usize;
    let (load_sl, claim_sl, on) = (loads, out_claims, &mut *out_n);
    let planned = plan_split_claims(ng, load_sl, cap, split_remaining);
    let n = planned.len().min(claim_sl.len());
    for (dst, src) in claim_sl[..n].iter_mut().zip(planned.iter()) {
        *dst = SiftSplitClaimC {
            owner: src.owner as i32,
            first: src.first,
            end: src.end,
        };
    }
    *on = n as i32;
    Ok(())
}
pub(crate) fn sift_rs_derived_tail_take_extents(
    to: &[SiftExtentC],

    to_at: &mut c_int,
    to_used: &mut u32,
    want: u64,
    out: &mut [SiftExtentC],

    pnto: &mut c_int,
) -> Result<(), sift_host::SiftError> {
    let (to_sl, at_ref, used_ref, out_sl, pnto_ref) =
        (to, &mut *to_at, &mut *to_used, out, &mut *pnto);
    let safe_to: Vec<TailExtent> = to_sl
        .iter()
        .map(|e| TailExtent {
            start: e.start,
            nblocks: e.nblocks,
        })
        .collect();
    let mut at = (*at_ref).max(0) as usize;
    let taken = take_tail_extents(&safe_to, &mut at, used_ref, want);
    *at_ref = at as i32;
    let n = taken.len().min(out_sl.len());
    for (dst, src) in out_sl[..n].iter_mut().zip(taken.iter()) {
        *dst = SiftExtentC {
            start: src.start,
            nblocks: src.nblocks,
        };
    }
    *pnto_ref = n as i32;
    Ok(())
}
pub(crate) fn sift_rs_derived_part_hi_block(
    header_blk: u32,
    stream_hi: u32,
    extlist_pages: &[u32],

    out_hi: &mut u32,
) -> Result<(), sift_host::SiftError> {
    let (pages, o) = (extlist_pages, &mut *out_hi);
    *o = part_hi_block(header_blk, stream_hi, pages);
    Ok(())
}
pub(crate) struct SiftRsDerivedBatchMetaNeedArgs<'a0, 'a1, 'a2, 'a3> {
    pub(crate) total_extents: &'a0 [u32],
    pub(crate) extents_off: &'a1 [u32],
    pub(crate) inline_meta_len: &'a2 [u32],
    pub(crate) nparts: c_int,
    pub(crate) dir_meta: u32,
    pub(crate) nto: u32,
    pub(crate) page_payload: u32,
    pub(crate) extent_size: u32,
    pub(crate) extlist_cap: u32,
    pub(crate) out_meta: &'a3 mut u32,
}
pub(crate) fn sift_rs_derived_batch_meta_need(
    SiftRsDerivedBatchMetaNeedArgs {
        total_extents,
        extents_off,
        inline_meta_len,
        nparts,
        dir_meta,
        nto,
        page_payload,
        extent_size,
        extlist_cap,
        out_meta,
    }: SiftRsDerivedBatchMetaNeedArgs<'_, '_, '_, '_>,
) -> Result<(), sift_host::SiftError> {
    let _np = nparts.max(0) as usize;
    let (te, eo, im, om) = (total_extents, extents_off, inline_meta_len, &mut *out_meta);
    *om = batch_tail_meta_need(BatchTailMetaNeedArgs {
        total_extents: te,
        extents_off: eo,
        inline_meta_len: im,
        dir_meta,
        nto,
        page_payload,
        extent_size,
        extlist_cap,
    });
    Ok(())
}
pub(crate) fn sift_rs_derived_next_tail_cut(
    cut: u32,
    span_cut: u32,
    hw: u32,
    min_blocks: u32,
    out_cut: &mut u32,
    out_cont: &mut bool,
) -> Result<(), sift_host::SiftError> {
    let (oc, ok) = (&mut *out_cut, &mut *out_cont);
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
}
pub(crate) fn sift_rs_derived_unchanged_sources(
    previous: &[SiftDerivedEpoch],

    fresh: &[SiftDerivedEpoch],

    cd_part_ids: &[u32],

    out_gens: &mut [u64],
    out_n: &mut u32,
) -> Result<(), sift_host::SiftError> {
    let (prev_c, fresh_c, cd_sl, out_sl, on) =
        (previous, fresh, cd_part_ids, out_gens, &mut *out_n);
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
}
pub(crate) fn sift_rs_derived_filter_retained(
    current_gens: &[u64],

    previous_gens: &[u64],
    nprev: c_int,
    retain_gens: &[u64],

    synthetic_base: u64,
    out_indices: &mut [c_int],
    out_n: &mut c_int,
) -> Result<(), sift_host::SiftError> {
    let _np = nprev.max(0) as usize;
    let (cur, prev, ret, out, on) = (
        current_gens,
        previous_gens,
        retain_gens,
        out_indices,
        &mut *out_n,
    );
    let kept = filter_retained_previous_gens(cur, prev, ret, synthetic_base);
    let n = kept.len().min(out.len());
    for (dst, &idx) in out[..n].iter_mut().zip(kept.iter()) {
        *dst = idx as i32;
    }
    *on = n as i32;
    Ok(())
}
