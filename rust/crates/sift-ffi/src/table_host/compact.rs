use sift_pg_table::host::CompactHost;

pub(super) static TABLE: CompactHost = CompactHost {
    #[cfg(feature = "host-pg")]
    sift_col_meta_note_ok:
        crate::f2::storage::compact::exec_core::vac_maint_api::sift_col_meta_note_ok,
    #[cfg(feature = "host-pg")]
    sift_compact_batch_begin:
        crate::f2::storage::compact::exec_core::batch_api::sift_compact_batch_begin,
    #[cfg(feature = "host-pg")]
    sift_compact_batch_end:
        crate::f2::storage::compact::exec_core::batch_api::sift_compact_batch_end,
    #[cfg(feature = "host-pg")]
    sift_compact_batch_publish:
        crate::f2::storage::compact::exec_core::batch_api::sift_compact_batch_publish,
    #[cfg(feature = "host-pg")]
    sift_compact_plan_rewrites_cut:
        crate::f2::storage::compact::exec_core::plan_api::sift_compact_plan_rewrites_cut,
    #[cfg(feature = "host-pg")]
    sift_epoch_parse: crate::f2::storage::compact::epoch::sift_epoch_parse,
    #[cfg(feature = "host-pg")]
    sift_f2_compact_policy:
        crate::f2::storage::compact::exec_core::vac_maint_api::sift_f2_compact_policy,
    #[cfg(feature = "host-pg")]
    sift_f2_fold_due: crate::f2::storage::compact::exec_core::vac_run_api::sift_f2_fold_due,
    #[cfg(feature = "host-pg")]
    sift_f2_maint_request_tier:
        crate::f2::storage::compact::exec_core::vac_req_plan_api::sift_f2_maint_request_tier,
    #[cfg(feature = "host-pg")]
    sift_f2_scope_refresh:
        crate::f2::storage::compact::exec_core::vac_maint_api::sift_f2_scope_refresh,
    #[cfg(feature = "host-pg")]
    sift_f2_vac_can_rewrite:
        crate::f2::storage::compact::exec_core::vac_run_api::sift_f2_vac_can_rewrite,
    #[cfg(feature = "host-pg")]
    sift_f2_vac_compact_group:
        crate::f2::storage::compact::exec_core::vac_run_api::sift_f2_vac_compact_group,
    #[cfg(feature = "host-pg")]
    sift_f2_vac_output_budget:
        crate::f2::storage::compact::exec_core::vac_run_api::sift_f2_vac_output_budget,
    #[cfg(feature = "host-pg")]
    sift_f2_vac_settle_or_seal_parts: |rel,
                                       cand,
                                       all,
                                       gens,
                                       ngens,
                                       settle_dv,
                                       dv_horizon,
                                       seal_hc,
                                       prechecked,
                                       nprechecked| {
        // SAFETY: the caller upholds the contract of the target.
        unsafe {
            crate::f2::storage::compact::vac_req_seal::sift_f2_vac_settle_or_seal_parts(
                rel,
                cand,
                all,
                gens,
                ngens,
                settle_dv,
                dv_horizon,
                seal_hc,
                prechecked.cast(),
                nprechecked,
            )
        }
    },
    #[cfg(feature = "host-pg")]
    sift_f2_vac_stage_chunk:
        crate::f2::storage::compact::exec_core::vac_run_api::sift_f2_vac_stage_chunk,
    #[cfg(feature = "host-pg")]
    sift_f2s_bridge_needed:
        crate::f2::storage::compact::exec_core::vac_run_api::sift_f2s_bridge_needed,
    #[cfg(feature = "host-pg")]
    sift_f2s_bridge_prune:
        crate::f2::storage::compact::exec_core::vac_maint_api::sift_f2s_bridge_prune,
    #[cfg(feature = "host-pg")]
    sift_maint_window: crate::f2::storage::compact::exec_core::vac_par_api::sift_maint_window,
    #[cfg(feature = "host-pg")]
    sift_manifest_new_gen: crate::f2::storage::compact::sink::sift_manifest_new_gen,
    #[cfg(feature = "host-pg")]
    sift_manifest_read_parts:
        crate::f2::storage::compact::exec_core::vac_run_api::sift_manifest_read_parts,
    #[cfg(feature = "host-pg")]
    sift_part_granule_dir: crate::f2::storage::compact::sink::sift_part_granule_dir,
};
