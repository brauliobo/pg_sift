use super::impact_members::CSiftScopeImpactPlan;
use sift_f2_scope_store::hooks_exec::{ImpactPartInfo, apply_pair_impact, compute_base_impact, plan_input_slice_take};
pub use sift_f2_scope_store::store_impact_slice_wire_types::ImpactPartInfoC;
pub(crate) fn sift_rs_f2b_impact_base(
    all_added: &[u64],
    dirty_added: &[u64],
    parts: &[ImpactPartInfoC],
    have_handoff: bool,
    nretired: u32,
    any_col_delta: bool,
    meta_part_dir_len: u64,
    meta_hdr_bytes: u64,
    ledger_first_nbytes: u64,
    out: &mut CSiftScopeImpactPlan,
) {
    let (all_sl, dirty_sl, p_sl) = (all_added, dirty_added, parts);
    let infos: Vec<ImpactPartInfo> = p_sl
        .iter()
        .map(|&ImpactPartInfoC { part_gen, ngranules, dirty_granules, nrows, ndead, nbytes, has_col_delta, .. }| {
            ImpactPartInfo { part_gen, ngranules, dirty_granules, nrows, ndead, nbytes, has_col_delta }
        })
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
    let o = &mut *out;
    o.dirty_parts += res.dirty_parts;
    o.dirty_granules += res.dirty_granules;
    o.dirty_rows += res.dirty_rows;
    o.est_rewrite_bytes += res.est_rewrite_bytes;
    o.metadata_only_handoff |= res.metadata_only_handoff;
}
pub(crate) fn sift_rs_f2b_impact_pair(
    out: &mut CSiftScopeImpactPlan,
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
pub(crate) fn sift_rs_f2b_input_slice_take(nbytes: &[u64], blcksz: u64, cap: u64, bytes_out: &mut u64) -> u32 {
    let sl = nbytes;
    let (take, bytes) = plan_input_slice_take(sl, blcksz, cap);
    *bytes_out = bytes;
    take
}
