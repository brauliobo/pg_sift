use super::impact_members::CSiftScopeImpactPlan;
use sift_f2_scope_store::hooks_exec::{
    ApplyPairImpactArgs, ComputeBaseImpactArgs, ImpactPartInfo, InputSliceSummary,
    apply_pair_impact, compute_base_impact, input_slice_accum_part, plan_input_slice_take,
};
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
pub(crate) struct SiftRsF2bImpactBaseArgs<'a0, 'a1, 'a2> {
    pub(crate) all_added: &'a0 [u64],
    pub(crate) dirty_added: &'a1 [u64],
    pub(crate) parts: &'a2 [ImpactPartInfoC],
    pub(crate) have_handoff: bool,
    pub(crate) nretired: u32,
    pub(crate) any_col_delta: bool,
    pub(crate) meta_part_dir_len: u64,
    pub(crate) meta_hdr_bytes: u64,
    pub(crate) ledger_first_nbytes: u64,
    pub(crate) out: *mut CSiftScopeImpactPlan,
}
pub(crate) unsafe fn sift_rs_f2b_impact_base(
    SiftRsF2bImpactBaseArgs {
        all_added,
        dirty_added,
        parts,
        have_handoff,
        nretired,
        any_col_delta,
        meta_part_dir_len,
        meta_hdr_bytes,
        ledger_first_nbytes,
        out,
    }: SiftRsF2bImpactBaseArgs<'_, '_, '_>,
) {
    unsafe {
        let (all_sl, dirty_sl, p_sl) = (all_added, dirty_added, parts);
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
        let res = compute_base_impact(ComputeBaseImpactArgs {
            all_added_gens: all_sl,
            dirty_added_gens: dirty_sl,
            parts: &infos,
            have_handoff,
            nretired,
            any_col_delta,
            meta_part_dir_len,
            meta_hdr_bytes,
            ledger_first_nbytes,
        });
        let o = &mut *out;
        o.dirty_parts += res.dirty_parts;
        o.dirty_granules += res.dirty_granules;
        o.dirty_rows += res.dirty_rows;
        o.est_rewrite_bytes += res.est_rewrite_bytes;
        o.metadata_only_handoff |= res.metadata_only_handoff;
    }
}
pub(crate) struct SiftRsF2bImpactPairArgs<'a0> {
    pub(crate) out: &'a0 mut CSiftScopeImpactPlan,
    pub(crate) kind: u8,
    pub(crate) changed_n: u32,
    pub(crate) ocr_nchunks: u32,
    pub(crate) marked_dirty_chunks: u32,
    pub(crate) marked_est_bytes: u64,
    pub(crate) ndirty_keys: u32,
    pub(crate) meta_nkeys: u32,
    pub(crate) total_linked_rows: u64,
    pub(crate) total_derived_bytes: u64,
}
pub(crate) fn sift_rs_f2b_impact_pair(
    SiftRsF2bImpactPairArgs {
        out,
        kind,
        changed_n,
        ocr_nchunks,
        marked_dirty_chunks,
        marked_est_bytes,
        ndirty_keys,
        meta_nkeys,
        total_linked_rows,
        total_derived_bytes,
    }: SiftRsF2bImpactPairArgs<'_>,
) {
    let o = &mut *out;
    o.pairs_dirty = true;
    o.metadata_only_handoff = false;
    if kind != 0 {
        o.changed_members = changed_n;
    }
    let (tc, dc, dg, dr, eb) = apply_pair_impact(ApplyPairImpactArgs {
        cur_dirty_granules: o.dirty_granules,
        cur_dirty_rows: o.dirty_rows,
        cur_est_bytes: o.est_rewrite_bytes,
        kind,
        changed_n,
        ocr_nchunks,
        marked_dirty_chunks,
        marked_est_bytes,
        ndirty_keys,
        meta_nkeys,
        total_linked_rows,
        total_derived_bytes,
    });
    if tc > 0 {
        o.total_chunks = tc;
    }
    o.dirty_chunks = dc;
    o.dirty_granules = dg;
    o.dirty_rows = dr;
    o.est_rewrite_bytes = eb;
}
pub(crate) fn sift_rs_f2b_input_slice_take(
    nbytes: &[u64],

    blcksz: u64,
    cap: u64,
    bytes_out: &mut u64,
) -> u32 {
    let sl = nbytes;
    let (take, bytes) = plan_input_slice_take(sl, blcksz, cap);
    *bytes_out = bytes;
    take
}
pub(crate) fn sift_rs_f2b_input_slice_accum(
    a: &mut InputSliceAccC,
    part_gen: u64,
    nrows: u64,
    nbytes: u64,
    ngranules: u32,
    part_id: u64,
    page_payload: u64,
) -> u32 {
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
