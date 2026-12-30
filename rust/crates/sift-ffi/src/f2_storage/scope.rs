use sift_pg_f2_storage::host::ScopeHost;
pub(super) const SCOPE_HOST: ScopeHost =
    ScopeHost {
        sift_f2_scope_meta_topk_in_reach: crate::f2::scope::exec::run::core::sift_f2_scope_meta_topk_in_reach,
        sift_agg_two_scope_eligible: crate::f2::scope::exec::two_scope::exec_plan::sift_agg_two_scope_eligible,
        sift_scope_am_stored_share: |a0, a1| unsafe {
            crate::f2::scope::store::am_rt::sift_scope_am_stored_share(a0.cast(), a1)
        },
        sift_f2s_bridge_attach: crate::f2::scope::store::bridge_rt::sift_f2s_bridge_attach,
        sift_f2s_bridge_begin: crate::f2::scope::store::bridge_rt::sift_f2s_bridge_begin,
        sift_f2s_bridge_finish: crate::f2::scope::store::bridge_rt::sift_f2s_bridge_finish,
        sift_f2s_bridge_needed: crate::f2::scope::store::bridge_rt::sift_f2s_bridge_needed,
        sift_f2s_bridge_prune: crate::f2::scope::store::bridge_rt::sift_f2s_bridge_prune,
        sift_f2s_lineage_has_consumers: crate::f2::scope::store::bridge_rt::sift_f2s_lineage_has_consumers,
        sift_f2_scope_fuse_size: crate::f2::scope::store::build_fused_rt::sift_f2_scope_fuse_size,
        sift_rs_f2b_ctree_verify: crate::f2::scope::store::chunk::planes_io::sift_rs_f2b_ctree_verify,
        sift_f2s_fresh_snapshot: crate::f2::scope::store::cur_rt::sift_f2s_fresh_snapshot,
        sift_f2s_pair_edits: |rel, ord, m, snap, keys, nkeys, km, out, nout| unsafe {
            crate::f2::scope::store::cur_rt::sift_f2s_pair_edits(
                crate::f2::scope::store::cur_rt::SiftF2sPairEditsArgs { rel, ord, m, snap, keys, nkeys, km, out, nout },
            )
        },
        sift_f2s_pairs_unchanged: crate::f2::scope::store::cur_rt::sift_f2s_pairs_unchanged,
        sift_f2s_pairs_unchanged_stamps: crate::f2::scope::store::cur_rt::sift_f2s_pairs_unchanged_stamps,
        sift_f2s_key_members: crate::f2::scope::store::io_api::sift_f2s_key_members,
        sift_scope_plan_synopsis_read_meta: crate::f2::scope::store::io_api::sift_scope_plan_synopsis_read_meta,
        sift_f2s_commit_lineage_cas: crate::f2::scope::store::lineage::api::sift_f2s_commit_lineage_cas,
        sift_f2s_lineage_abort: crate::f2::scope::store::lineage::api::sift_f2s_lineage_abort,
        sift_f2s_lineage_attach_run: |rel,
                                      part_id,
                                      draft,
                                      inputs,
                                      stride,
                                      nold,
                                      outputs,
                                      nnew,
                                      pure_granule_order,
                                      dead_dropped,
                                      aborted_dropped,
                                      folded_deltas,
                                      fold_buf,
                                      prep,
                                      edit,
                                      rel_ext,
                                      nrel| unsafe {
            crate::f2::scope::store::lineage::api::sift_f2s_lineage_attach_run(
                crate::f2::scope::store::lineage::api::SiftF2sLineageAttachRunArgs {
                    rel,
                    part_id,
                    draft,
                    inputs,
                    stride,
                    nold,
                    outputs,
                    nnew,
                    pure_granule_order,
                    dead_dropped,
                    aborted_dropped,
                    folded_deltas,
                    fold_buf,
                    prep,
                    edit,
                    rel_ext,
                    nrel,
                },
            )
        },
        sift_f2s_lineage_fold_add: crate::f2::scope::store::lineage::api::sift_f2s_lineage_fold_add,
        sift_f2s_scope_dependents: crate::f2::scope::store::lineage::api::sift_f2s_scope_dependents,
        sift_f2s_unnamed_named: crate::f2::scope::store::unnamed::sift_f2s_unnamed_named,
        sift_f2_scope_request_refresh: crate::f2::scope::store::ops_api::sift_f2_scope_request_refresh,
        sift_scope_plan_synopsis_find_key: crate::f2::scope::store::plan_synopsis::sift_scope_plan_synopsis_find_key,
        sift_scope_plan_synopsis_may_have_key:
            crate::f2::scope::store::plan_synopsis::sift_scope_plan_synopsis_may_have_key,
        sift_f2s_lineage_free: crate::f2::scope::store::prebuilt_lineage::sift_f2s_lineage_free,
        sift_rs_f2b_lineage_read: crate::f2::scope::store::prebuilt_lineage::sift_rs_f2b_lineage_read,
        sift_f2_scope_refresh: crate::f2::scope::store::refresh::main_rt::sift_f2_scope_refresh,
        sift_f2_scope_refresh_merged: crate::f2::scope::store::refresh::main_rt::sift_f2_scope_refresh_merged,
        sift_f2_scope_build_member_router_storage:
            crate::f2::scope::store::route_rt::sift_f2_scope_build_member_router_storage,
        sift_f2_scope_build_router: |rel, ord, snap, keys, nkeys, km, span, mcxt| unsafe {
            crate::f2::scope::store::route_rt::sift_f2_scope_build_router(
                crate::f2::scope::store::route_rt::SiftF2ScopeBuildRouterArgs {
                    rel,
                    ord,
                    snap,
                    keys,
                    nkeys,
                    km,
                    span,
                    mcxt,
                },
            )
        },
        sift_f2_scope_build_router_storage: |storage_ptr, ord, snap, keys, nkeys, km, span_ptr, mcxt| unsafe {
            crate::f2::scope::store::route_rt::sift_f2_scope_build_router_storage(
                crate::f2::scope::store::route_rt::SiftF2ScopeBuildRouterStorageArgs {
                    storage_ptr,
                    ord,
                    snap,
                    keys,
                    nkeys,
                    km,
                    span_ptr,
                    mcxt,
                },
            )
        },
        sift_f2_scope_probe_members: |storage_ptr, ord, snap, keys, nkeys, members, nmembers, keep| unsafe {
            crate::f2::scope::store::route_rt::sift_f2_scope_probe_members(
                crate::f2::scope::store::route_rt::SiftF2ScopeProbeMembersArgs {
                    storage_ptr,
                    ord,
                    snap,
                    keys,
                    nkeys,
                    members,
                    nmembers,
                    keep,
                },
            )
        },
        sift_f2s_release_made_quiet: crate::f2::scope::store::scan_storage::sift_f2s_release_made_quiet,
        sift_f2_scope_layout_storage: crate::f2::scope::store::scope_open_rt::sift_f2_scope_layout_storage,
        sift_f2_scope_keymap: crate::f2::scope::store::scope_open_rt::sift_f2_scope_keymap,
        sift_f2_scope_reads_any: crate::f2::scope::store::scope_open_rt::sift_f2_scope_reads_any,
        sift_f2_scoped: crate::f2::scope::store::scope_open_rt::sift_f2_scoped,
        sift_f2s_write_sections: crate::f2::scope::store::storage_api::sift_f2s_write_sections,
        sift_scope_storage_open: crate::f2::scope::store::storage_api::sift_scope_storage_open,
    };
