//! Phase visit counters ported from `postgres/buf/tier/compact.c`.

use core::ffi::c_int;

#[cfg(feature = "testing")]
const F2ST_SPECS: [Option<(&[u8], &[u8])>; 95] = [
    Some((b"scope.members.lookup", b"f2_scope_key_members.visits")),
    Some((b"col.stage.delete", b"pdel_lookup.visits")),
    Some((b"col.scan.schedule", b"store_part_wanted.visits")),
    Some((b"col.scan.schedule", b"f2_store_morsel_stream.visits")),
    Some((b"col.tier.read", b"verify_batch.visits")),
    Some((b"col.compact.transform_log", b"root_pin_cb.visits")),
    Some((b"col.compact.transform_log", b"preagg_index_needs_str_dicts.visits")),
    None,
    None,
    None,
    Some((b"core.maint.partition", b"drain.visits")),
    Some((b"core.maint.partition", b"index_window.visits")),
    Some((b"core.maint.partition", b"compact_foreground.visits")),
    Some((b"core.maint.partition", b"index_vacuum.visits")),
    None,
    Some((b"col.tier.cache", b"cache_publish.visits")),
    Some((b"col.tier.cache", b"recover_directory.visits")),
    Some((b"col.tier.read", b"next_chunk.visits")),
    Some((b"col.tier.read", b"scatter_chunk.visits")),
    Some((b"col.tier.read", b"cache_read_batch.visits")),
    Some((b"col.tier.read", b"remote_read_ranges.visits")),
    Some((b"col.tier.sweep", b"mark_exists.visits")),
    Some((b"col.tier.sweep", b"sweep_store.visits")),
    Some((b"core.cache.eviction", b"opened_for.visits")),
    Some((b"col.compact.plan", b"compact_walk.visits")),
    Some((b"col.granule.refresh", b"append_source.visits")),
    Some((b"col.preagg.compact_merge", b"assemble_lineage.visits")),
    Some((b"col.compact.transform_log", b"coalesce_granule_runs.visits")),
    Some((b"col.compact.transform_log", b"finalize_draft_concat_runs.visits")),
    Some((b"col.compact.transform_log", b"finalize_draft_fold_state.visits")),
    Some((b"col.compact.transform_log", b"parse_event_bytes.visits")),
    Some((b"col.compact.transform_log", b"parse_corr_bytes.visits")),
    Some((b"col.compact.transform_log", b"encode_event_bytes.visits")),
    Some((b"col.compact.transform_log", b"write_root_part_merged.visits")),
    Some((b"col.compact.transform_log", b"merge_out_idx.visits")),
    Some((b"col.compact.transform_log", b"copy_legacy_part_refs.visits")),
    Some((b"col.compact.transform_log", b"draft_from_legacy_event.visits")),
    Some((b"col.compact.transform_log", b"copy_ext_if_wanted.visits")),
    Some((b"col.compact.transform_log", b"pin_root_entry.visits")),
    Some((b"col.compact.transform_log", b"append_scope_part_refs.visits")),
    Some((b"col.compact.transform_log", b"expand_one_hop.visits")),
    Some((b"col.compact.transform_log", b"extract_event_fold_state.visits")),
    Some((b"col.compact.transform_log", b"free_resolved_chain.visits")),
    Some((b"col.compact.transform_log", b"init_resolved_from_event.visits")),
    Some((b"col.compact.transform_log", b"pack_resolved_view.visits")),
    Some((b"col.preagg.compact_merge", b"code_map_is_identity.visits")),
    Some((b"col.compact.transform_log", b"find_output.visits")),
    Some((b"col.compact.transform_log", b"legacy_lineage_build_hybrid.visits")),
    Some((b"col.compact.transform_log", b"legacy_assemble_lineage.visits")),
    Some((b"col.compact.transform_log", b"legacy_lineage_build_full.visits")),
    Some((b"col.granule.refresh", b"compact_build.visits")),
    Some((b"col.granule.refresh", b"compact_build_hybrid.visits")),
    Some((b"col.preagg.compact_merge", b"lineage_read.visits")),
    Some((b"col.preagg.compact_merge", b"lineage_source_gens.visits")),
    Some((b"col.preagg.compact_merge", b"lineage_dict_map.visits")),
    Some((b"col.preagg.compact_merge", b"code_map_is_identity.visits")),
    Some((b"col.preagg.compact_merge", b"lineage_build_hybrid.visits")),
    Some((b"col.preagg.compact_merge", b"lineage_build_full.visits")),
    Some((b"col.compact.transform_log", b"draft_add_folds.visits")),
    Some((b"col.compact.transform_log", b"draft_capture_generic.visits")),
    Some((b"col.compact.transform_log", b"draft_clone.visits")),
    Some((b"col.compact.transform_log", b"inline_ok.visits")),
    Some((b"col.compact.transform_log", b"collect_inline_inputs.visits")),
    Some((b"col.compact.transform_log", b"find_output.visits")),
    Some((b"col.compact.transform_log", b"prepare_batch.visits")),
    Some((b"col.compact.transform_log", b"part_blocks.visits")),
    Some((b"col.compact.transform_log", b"verify.visits")),
    Some((b"col.compact.transform_log", b"max_seq_at_version.visits")),
    Some((b"col.compact.transform_log", b"prune.visits")),
    Some((b"col.compact.transform_log", b"root_cache_oldest.visits")),
    Some((b"col.compact.transform_log", b"root_cache_evict_one.visits")),
    Some((b"col.compact.transform_log", b"root_cache_bytes.visits")),
    Some((b"col.compact.transform_log", b"ensure_root_cache.visits")),
    Some((b"col.compact.transform_log", b"root_cache_install.visits")),
    Some((b"col.preagg.compact_merge", b"folded_bloom_and_watermark.visits")),
    Some((b"col.compact.transform_log", b"batch_push_xform.visits")),
    Some((b"col.compact.transform_log", b"batch_record_xform.visits")),
    Some((b"col.compact.publish", b"stage_outputs.visits")),
    Some((b"col.compact.publish", b"compact_batch_stage.visits")),
    Some((b"col.compact.publish", b"compact_batch_end.visits")),
    Some((b"col.derived.lineage", b"write_side.visits")),
    Some((b"col.derived.lineage", b"write_outputs.visits")),
    Some((b"col.compact.publish", b"compact_online.visits")),
    Some((b"col.compact.plan", b"compact_write_slice.visits")),
    Some((b"col.compact.publish", b"compact_batch_write.visits")),
    Some((b"col.compact.plan", b"share_directories.visits")),
    Some((b"col.compact.plan", b"share_of.visits")),
    Some((b"col.compact.plan", b"run_share.visits")),
    Some((b"col.preagg.compact_merge", b"interleave_side.visits")),
    Some((b"col.preagg.compact_merge", b"rewrites_keep_epochs.visits")),
    Some((b"table.delta.lookup", b"point_row.visits")),
    Some((b"table.delta.lookup", b"cdi_point_pred.visits")),
    Some((b"col.build.validate", b"copy_slab_page.visits")),
    Some((b"col.build.validate", b"visit_slab_page.visits")),
    Some((b"col.build.validate", b"build_membership.visits")),
];

#[cfg(feature = "testing")]
fn f2st_table() -> &'static [usize; F2ST_SPECS.len()] {
    use core::ffi::CStr;
    use sift_pg_base::pg::bounds::{phases, resources};
    use std::sync::OnceLock;

    static TABLE: OnceLock<[usize; F2ST_SPECS.len()]> = OnceLock::new();
    TABLE.get_or_init(|| {
        let (phases, resources) = (phases(), resources());
        let mut out = [usize::MAX; F2ST_SPECS.len()];
        for (i, res) in resources.iter().enumerate() {
            let Some(rid) = res.id.get().map(CStr::to_bytes) else { continue };
            let Some(pid) = phases.get(res.phase as usize).and_then(|p| p.id.get()).map(CStr::to_bytes) else {
                continue;
            };
            for (k, spec) in F2ST_SPECS.iter().enumerate() {
                if *spec == Some((pid, rid)) {
                    out[k] = i;
                }
            }
        }
        out
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_f2st_phase_visit(w: c_int) {
    #[cfg(feature = "testing")]
    if w >= 0 {
        if let Some(&rid) = f2st_table().get(w as usize).filter(|&&rid| rid > 0 && rid < 4096) {
            unsafe {
                let p = (&raw mut sift_pg_base::pg::bounds::sift_backend_visits).cast::<u64>();
                if let Some(slot) = sift_pg_base::guard::opt_slice_mut(p, 4096).get_mut(rid) {
                    *slot = slot.wrapping_add(1);
                }
            }
        }
    }
    #[cfg(not(feature = "testing"))]
    let _ = w;
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_tier_phase_visit(w: c_int) {
    if (0..10).contains(&w) {
        sift_f2st_phase_visit(14 + w);
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_compact_phase_visit(v: c_int) {
    if (0..23).contains(&v) {
        sift_f2st_phase_visit(24 + v);
    }
}
