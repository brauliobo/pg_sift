use core::ffi::CStr;
use sift_f2_scope_store::cfg_plan::{
    CfgColMeta, classify_ring_kind, is_measure_leaf, is_mem_leaf, is_member_ok, is_path_leaf, is_plain_leaf,
    validate_measures_option,
};
use sift_f2_scope_store::hooks_exec2::{
    ScopeRefId, build_group_estart, cow_dir_any_moved, pair_pages_bsearch_span, scope_refs_cas_match,
    scope_refs_superseded_pairs,
};
pub(crate) fn group_starts(counts: &[i64], isnull: &[bool], dst: &mut [u32]) -> u32 {
    let starts = build_group_estart(counts, isnull);
    dst.copy_from_slice(&starts);
    starts.last().copied().unwrap_or(0)
}
pub use sift_f2_scope_store::store_cfg_hooks_wire_types::{F2bCfgColMetaC, F2bScopeRefIdC};
fn to_ref_ids(sl: &[F2bScopeRefIdC]) -> Vec<ScopeRefId> {
    sl.iter()
        .map(|r| ScopeRefId { scope_ord: r.scope_ord, flags: r.flags, header_blk: r.header_blk, meta_gen: r.meta_gen })
        .collect()
}
pub(crate) fn sift_rs_f2b_scope_refs_cas_match(c: &[F2bScopeRefIdC], e: &[F2bScopeRefIdC]) -> bool {
    scope_refs_cas_match(&to_ref_ids(c), &to_ref_ids(e))
}
pub(crate) fn superseded_pairs(old: &[F2bScopeRefIdC], new: &[F2bScopeRefIdC], held: u8) -> Vec<(usize, usize)> {
    scope_refs_superseded_pairs(&to_ref_ids(old), &to_ref_ids(new), held)
}
pub(crate) fn sift_rs_f2b_cow_dir_any_moved(span_gens: &[u64], moved_gens: &[u64]) -> bool {
    let (sg, mg) = (span_gens, moved_gens);
    cow_dir_any_moved(sg, mg)
}
pub(crate) fn sift_rs_f2b_pair_pages_bsearch(span_ids: &[i64], target: i64) -> u32 {
    pair_pages_bsearch_span(span_ids, target) as u32
}
pub(crate) fn to_cfg_meta(c: &F2bCfgColMetaC) -> CfgColMeta {
    CfgColMeta {
        parent: c.parent,
        flags: c.flags,
        lanes: c.lanes,
        lane: c.lane,
        kind: c.kind,
        store: c.store,
        col_type: c.col_type,
        has_path: c.has_path,
        kept: c.kept,
        is_key_order: c.is_key_order,
    }
}
pub(crate) fn sift_rs_f2b_cfg_is_plain_leaf(c: &F2bCfgColMetaC) -> bool {
    is_plain_leaf(&to_cfg_meta(&*c))
}
pub(crate) fn sift_rs_f2b_cfg_ring_kind(c: &F2bCfgColMetaC) -> i32 {
    classify_ring_kind(&to_cfg_meta(&*c))
}
pub(crate) fn sift_rs_f2b_cfg_is_path_leaf(c: &F2bCfgColMetaC) -> bool {
    is_path_leaf(&to_cfg_meta(&*c))
}
pub(crate) fn sift_rs_f2b_cfg_is_measure_leaf(c: &F2bCfgColMetaC) -> bool {
    is_measure_leaf(&to_cfg_meta(&*c))
}
pub(crate) fn sift_rs_f2b_cfg_is_mem_leaf(c: &F2bCfgColMetaC) -> bool {
    is_mem_leaf(&to_cfg_meta(&*c))
}
pub(crate) fn sift_rs_f2b_cfg_is_member_ok(is_table: bool, c: &F2bCfgColMetaC) -> bool {
    is_member_ok(is_table, &to_cfg_meta(&*c))
}
pub(crate) fn sift_rs_f2b_cfg_validate_measures(val: Option<&CStr>, max_meas: u32) -> bool {
    let bytes = val.map(CStr::to_bytes);
    validate_measures_option(bytes, max_meas as usize)
}
