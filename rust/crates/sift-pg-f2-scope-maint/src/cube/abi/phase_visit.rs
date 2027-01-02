#[cfg(feature = "testing")]
fn record_scope_visit(id: usize) {
    // (phase_id, resource_id) matching `SIFT_RESOURCES_SCOPE` in `include/core/bounds/resources/scope.h`.
    const VISITS: [(&[u8], &[u8]); 175] = [
        (b"scope_build_windows", b"sbld_unspill.visits"),
        (b"scope_build_windows", b"fold_key.visits"),
        (b"scope_build_windows", b"emit_key_nodes_coalesced_pool.visits"),
        (b"scope_build_windows", b"build_end_emit.visits"),
        (b"scope_build_merge", b"build_end_emit.visits"),
        (b"scope_refresh_part_local", b"add_part_owned.visits"),
        (b"scope_cube_cut", b"member_rows.visits"),
        (b"scope_cube_cut", b"granule_cut.visits"),
        (b"scope_build_windows", b"homes_keep_part.visits"),
        (b"scope_build_windows", b"remap_arrival.visits"),
        (b"scope_build_windows", b"save_time.visits"),
        (b"scope_build_windows", b"merge_time.visits"),
        (b"scope_build_windows", b"sbld_key_reset_cb.visits"),
        (b"scope_refresh_absorb", b"note_owners.visits"),
        (b"scope_refresh_absorb", b"note_edited.visits"),
        (b"scope_refresh_absorb", b"scope_member_lower.visits"),
        (b"scope_refresh_absorb", b"scope_held_granules.visits"),
        (b"scope_refresh_absorb", b"take_key.visits"),
        (b"scope_refresh_absorb", b"noted_dirty.visits"),
        (b"scope_refresh_absorb", b"scope_dirty_rows.visits"),
        (b"scope_refresh_absorb", b"add_leaves.visits"),
        (b"scope_build_members", b"em_hll_union.visits"),
        (b"scope_build_members", b"em_spill.visits"),
        (b"scope_build_members", b"em_finish.visits"),
        (b"scope_build_members", b"em_split.visits"),
        (b"scope_build_members", b"em_stitch.visits"),
        (b"scope_cube_pack", b"scope_write_months.visits"),
        (b"scope_build_flat", b"scope_write_flat.visits"),
        (b"scope_build_merge", b"emit_parts.visits"),
        (b"scope_native_v3", b"join_key_stream.visits"),
        (b"scope_native_v3", b"bloom_popcount.visits"),
        (b"scope_cube_pack", b"l1_encode_full.visits"),
        (b"scope_native_v3", b"excl_ensure.visits"),
        (b"scope_native_v3", b"excl_merge_key.visits"),
        (b"scope_native_v3", b"join_merge_l2.visits"),
        (b"scope_refresh_part_local", b"refresh_kept_load.visits"),
        (b"scope_cube_cut", b"member_write.visits"),
        (b"scope_cube_cut", b"sbld_member_put.visits"),
        (b"scope_cube_cut", b"member_head.visits"),
        (b"scope_cube_cut", b"member_merge.visits"),
        (b"scope_cube_cut", b"sbld_member_sort.visits"),
        (b"scope_cube_cut", b"sbld_member_next.visits"),
        (b"scope_build_merge", b"merge_entries.visits"),
        (b"scope_build_merge", b"merge_slices.visits"),
        (b"scope_merge_keys", b"sec_win_read.visits"),
        (b"scope_merge_keys", b"win_l1_read.visits"),
        (b"scope_merge_keys", b"win_excl_read.visits"),
        (b"scope_merge_keys", b"merge_key_range.visits"),
        (b"scope_build_merge", b"merge_with_pools.visits"),
        (b"scope_build_members", b"merge_members.visits"),
        (b"scope_build_members", b"stitch_members.visits"),
        (b"scope_pair_ckpt_v2", b"mpost_note_coarse.visits"),
        (b"scope_pair_ckpt_v2", b"mpost_note_granule.visits"),
        (b"scope_pair_ckpt_v2", b"mpost_build_layout.visits"),
        (b"scope_pair_ckpt_v2", b"mpost_local_to_global.visits"),
        (b"scope_pair_ckpt_v2", b"find_coarse.visits"),
        (b"scope_pair_ckpt_v2", b"encode_member_grans.visits"),
        (b"scope_pair_ckpt_v2", b"mpost_finish.visits"),
        (b"scope_pair_ckpt_v2", b"mpost_mw_push_block.visits"),
        (b"scope_pair_ckpt_v2", b"mpost_collect_pids.visits"),
        (b"scope_pair_ckpt_v2", b"decode_member_grans.visits"),
        (b"scope_pair_ckpt_v2", b"mpost_check.visits"),
        (b"scope_pair_ckpt_v2", b"mpost_lookup_in_part.visits"),
        (b"scope_pair_ckpt_v2", b"mpost_lookup_parts.visits"),
        (b"scope_pair_ckpt_v2", b"mw_copy_part_verbatim.visits"),
        (b"scope_pair_ckpt_v2", b"decode_part_to_acc.visits"),
        (b"scope_pair_ckpt_v2", b"mpost_merge_sources.visits"),
        (b"scope_pair_ckpt_v2", b"decode_meta_part.visits"),
        (b"scope_pair_ckpt_v2", b"mpost_refresh_merge.visits"),
        (b"scope_pair_probe", b"scope_member_pairmap.visits"),
        (b"scope_pair_ckpt_v2", b"pck2_check.visits"),
        (b"scope_pair_ckpt_v2", b"stage_flush.visits"),
        (b"scope_pair_ckpt_v2", b"pck2_write_iter.visits"),
        (b"scope_pair_ckpt_v2", b"pck2_find_block.visits"),
        (b"scope_pair_ckpt_v2", b"pck2_lookup.visits"),
        (b"scope_pair_ckpt_v2", b"pck2_fetch_block_bytes.visits"),
        (b"scope_pair_ckpt_v2", b"pck2_iter_next.visits"),
        (b"scope_pair_ckpt_v2", b"pck2_iter_close.visits"),
        (b"scope_pair_ckpt_v2", b"pck2_iter_open.visits"),
        (b"scope_pair_ckpt_v2", b"spm_iter_next.visits"),
        (b"scope_pair_ckpt_v2", b"spm_iter_close.visits"),
        (b"scope_pair_ckpt_v2", b"spm_iter_open.visits"),
        (b"scope_pair_ckpt_v2", b"route_iter_next.visits"),
        (b"scope_pair_ckpt_v2", b"ent_route_iter_open.visits"),
        (b"scope_pair_ckpt_v2", b"pair_iter_diff.visits"),
        (b"scope_pair_ckpt_v2", b"pck2_decode_block.visits"),
        (b"scope_pair_ckpt_v2", b"pck2_probe_lower_bound.visits"),
        (b"scope_pair_ckpt_v2", b"pck2_probe_member_at.visits"),
        (b"scope_pair_ckpt_v2", b"pck2_probe_ordinal_at.visits"),
        (b"scope_pair_ckpt_v2", b"pck2_probe_key_at.visits"),
        (b"scope_pair_ckpt_v2", b"pck2_probe_close.visits"),
        (b"scope_pair_ckpt_v2", b"pck2_pairmap.visits"),
        (b"scope_refresh_part_local", b"part_id_in.visits"),
        (b"scope_refresh_part_local", b"granule_part_id.visits"),
        (b"scope_refresh_part_local", b"u64_in_sorted.visits"),
        (b"scope_refresh_part_local", b"u64_sort_dedup.visits"),
        (b"scope_refresh_part_local", b"pcw_init_budget.visits"),
        (b"scope_refresh_part_local", b"pcw_push_entry.visits"),
        (b"scope_refresh_part_local", b"pcw_copy_key_filtered.visits"),
        (b"scope_refresh_part_local", b"pcw_merge_group.visits"),
        (b"scope_refresh_part_local", b"pcw_finish.visits"),
        (b"scope_refresh_part_local", b"sbld_pcontrib_fold_key.visits"),
        (b"scope_refresh_part_local", b"sbld_pcontrib_prepare.visits"),
        (b"scope_refresh_part_local", b"pcontrib_merge_sources.visits"),
        (b"scope_refresh_part_local", b"refresh_all_parts_dirty.visits"),
        (b"scope_refresh_part_local", b"plan_drops_part_local.visits"),
        (b"scope_refresh_part_local", b"pcontrib_load_cold.visits"),
        (b"scope_build_merge", b"scpool_init_entries.visits"),
        (b"scope_build_merge", b"pool_write.visits"),
        (b"scope_build_merge", b"scpool_copy_blocks.visits"),
        (b"scope_build_merge", b"pool_read_owned.visits"),
        (b"scope_build_windows", b"sort_batch.visits"),
        (b"scope_build_windows", b"sort_grow.visits"),
        (b"scope_build_windows", b"scsort_put.visits"),
        (b"scope_build_windows", b"sort_merge.visits"),
        (b"scope_build_windows", b"scsort_finish.visits"),
        (b"scope_refresh_part_local", b"bytes_dup.visits"),
        (b"scope_refresh_part_local", b"repair_outputs_keep.visits"),
        (b"scope_pair_ckpt_v2", b"mpost_hit_cb.visits"),
        (b"scope_pair_ckpt_v2", b"granules_hit.visits"),
        (b"scope_refresh_absorb", b"held_granules_hit.visits"),
        (b"scope_refresh_part_local", b"refresh_dirty.visits"),
        (b"scope_native_v3", b"retire_parts.visits"),
        (b"scope_refresh_part_local", b"prepare_part_swap.visits"),
        (b"scope_refresh_absorb", b"psub_add_many.visits"),
        (b"scope_refresh_absorb", b"delta_part.visits"),
        (b"scope_refresh_absorb", b"delta_gone.visits"),
        (b"scope_refresh_absorb", b"fold_granule.visits"),
        (b"scope_refresh_absorb", b"swap_slice.visits"),
        (b"scope_refresh_absorb", b"delta_free.visits"),
        (b"scope_refresh_absorb", b"keep_moved.visits"),
        (b"scope_refresh_absorb", b"take_node.visits"),
        (b"scope_refresh_absorb", b"scope_keep_l2.visits"),
        (b"scope_refresh_absorb", b"scope_take_rows.visits"),
        (b"scope_refresh_absorb", b"scope_free_taken.visits"),
        (b"scope_refresh_absorb", b"scope_slice_swaps.visits"),
        (b"scope_refresh_absorb", b"scope_absorbed_add.visits"),
        (b"scope_refresh_absorb", b"scope_absorbed_keep.visits"),
        (b"scope_refresh_absorb", b"set_cells.visits"),
        (b"scope_read_overlay", b"check_part.visits"),
        (b"scope_read_overlay", b"read_deltas.visits"),
        (b"scope_read_overlay", b"delta_lower.visits"),
        (b"scope_read_overlay", b"scope_absorbed_cells.visits"),
        (b"scope_read_overlay", b"scope_absorbed_read.visits"),
        (b"scope_read_overlay", b"ent_lower.visits"),
        (b"scope_read_overlay", b"scope_absorbed_span_rows.visits"),
        (b"scope_native_v3", b"crc32c_update.visits"),
        (b"scope_native_v3", b"build_part_dir.visits"),
        (b"scope_native_v3", b"collect_append.visits"),
        (b"scope_native_v3", b"emit_part_dir.visits"),
        (b"scope_native_v3", b"emit_part_cubes.visits"),
        (b"scope_native_v3", b"meta_open.visits"),
        (b"scope_native_v3", b"part_owner_at.visits"),
        (b"scope_native_v3", b"copy_parts.visits"),
        (b"scope_native_v3", b"find_run_in_part.visits"),
        (b"scope_native_v3", b"part_dir_find.visits"),
        (b"scope_native_v3", b"resolve_local.visits"),
        (b"scope_native_v3", b"gidx_part.visits"),
        (b"scope_native_v3", b"granule_part_id.visits"),
        (b"scope_native_v3", b"route_key_range.visits"),
        (b"scope_native_v3", b"unreachable_bytes.visits"),
        (b"scope_native_v3", b"foreach_key_blob.visits"),
        (b"scope_native_v3", b"blob_month_cube.visits"),
        (b"scope_native_v3", b"key_cube_merge.visits"),
        (b"scope_native_v3", b"days_scan.visits"),
        (b"scope_native_v3", b"excl_cube.visits"),
        (b"scope_native_v3", b"excl_year_cube.visits"),
        (b"scope_native_v3", b"excl_months.visits"),
        (b"scope_pair_probe", b"route_close.visits"),
        (b"scope_spill_encode", b"scope_spill_flush.visits"),
        (b"scope_spill_encode", b"scope_spill_index.visits"),
        (b"scope_spill_encode", b"scope_spill_read_block.visits"),
        (b"scope_spill_encode", b"scope_spill_window.visits"),
        (b"scope_spill_encode", b"spill_read_encoded.visits"),
        (b"scope_spill_encode", b"spill_write.visits"),
    ];
    static MAP: std::sync::OnceLock<[usize; VISITS.len()]> = std::sync::OnceLock::new();
    let map = MAP.get_or_init(|| {
        core::array::from_fn(|i| crate::host::sift_resolve_resource_id(VISITS[i].0, VISITS[i].1).unwrap_or(usize::MAX))
    });
    if let Some(&rid) = map.get(id).filter(|&&rid| rid != usize::MAX) {
        crate::host::sift_inc_resource_visit(rid);
    }
}

#[inline]
pub(crate) fn sift_f2a_phase_visit(id: u32) {
    #[cfg(feature = "testing")]
    record_scope_visit(id as usize);
    #[cfg(not(feature = "testing"))]
    let _ = id;
}
macro_rules! phase_fn {
    ($($name:ident($base:expr, $lim:expr);)*) => { $(
        #[inline]
        pub(crate) fn $name(which: u32) { if which < $lim { sift_f2a_phase_visit($base + which); } }
    )* };
}
phase_fn! {
    sift_f2a_bld_phase_visit(0, 10);
    sift_f2a_phase_visit_build_time(10, 3);
    sift_f2a_phase_visit_dirty(13, 7);
    sift_f2a_phase_visit_em(21, 3);
    sift_f2a_phase_visit_em_read(24, 2);
    sift_f2a_phase_visit_emit(26, 3);
    sift_f2a_phase_visit_join_coal(30, 5);
    sift_f2a_phase_visit_member(36, 6);
    sift_f2a_phase_visit_merge(42, 7);
    sift_f2a_phase_visit_merge_par(49, 2);
    sift_f2a_phase_visit_mpost(51, 9);
    sift_f2a_phase_visit_mpost_read(60, 9);
    sift_f2a_phase_visit_pck2(70, 22);
    sift_f2a_phase_visit_pcontrib(92, 15);
    sift_f2a_phase_visit_pool(107, 9);
    sift_f2a_phase_visit_refresh(116, 8);
    sift_f2a_phase_visit_row_delta(125, 21);
    sift_f2a_phase_visit_v3(146, 22);
}
#[inline]
pub(crate) fn sift_f2a_phase_visit_dirty_sub(_: u32) {
    sift_f2a_phase_visit(20);
}
#[inline]
pub(crate) fn sift_f2a_phase_visit_join(_: u32) {
    sift_f2a_phase_visit(29);
}
#[inline]
pub(crate) fn sift_f2a_phase_visit_kept_load() {
    sift_f2a_phase_visit(35);
}
#[inline]
pub(crate) fn sift_f2a_phase_visit_pairmap() {
    sift_f2a_phase_visit(69);
}
#[inline]
pub(crate) fn sift_f2a_phase_visit_repair_plan() {
    sift_f2a_phase_visit(124);
}
#[inline]
pub(crate) fn sift_f2a_phase_visit_spill(which: u32) {
    sift_f2a_phase_visit(169 + which);
}
