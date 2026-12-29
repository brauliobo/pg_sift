use sift_pg_table::host::CompactHost;
pub(super) static TABLE: CompactHost = CompactHost {
    sift_col_meta_note_ok:
        crate::f2::storage::compact::runner::vac::maint_api::sift_col_meta_note_ok,
    sift_compact_batch_begin:
        crate::f2::storage::compact::runner::batch_api::sift_compact_batch_begin,
    sift_compact_batch_end: crate::f2::storage::compact::runner::batch_api::sift_compact_batch_end,
    sift_compact_batch_publish:
        crate::f2::storage::compact::runner::batch_api::sift_compact_batch_publish_try,
    sift_compact_plan_rewrites_cut:
        crate::f2::storage::compact::runner::plan_api::sift_compact_plan_rewrites_cut,
    sift_epoch_parse: crate::f2::storage::compact::epoch::sift_epoch_parse,
    sift_f2_compact_policy:
        crate::f2::storage::compact::runner::vac::maint_api::sift_f2_compact_policy,
    sift_f2_fold_due: crate::f2::storage::compact::runner::vac::run_api::sift_f2_fold_due,
    sift_f2_maint_request_tier:
        crate::f2::storage::compact::runner::vac::req_plan_api::sift_f2_maint_request_tier,
    sift_f2_scope_refresh:
        crate::f2::storage::compact::runner::vac::maint_api::sift_f2_scope_refresh,
    sift_f2_vac_can_rewrite:
        crate::f2::storage::compact::runner::vac::run_api::sift_f2_vac_can_rewrite,
    sift_f2_vac_compact_group: |rel,
                                spec,
                                e,
                                gens,
                                ngens,
                                action,
                                keep_level,
                                keep_dead,
                                scoped,
                                horizon,
                                cut,
                                cx,
                                res,
                                progress| unsafe {
        crate::f2::storage::compact::runner::vac::run_api::sift_f2_vac_compact_group(
            crate::f2::storage::compact::runner::vac::run_api::SiftF2VacCompactGroupArgs {
                rel,
                spec,
                e,
                gens,
                ngens,
                action,
                keep_level,
                keep_dead,
                scoped,
                horizon,
                cut,
                cx,
                res,
                progress,
            },
        )
    },
    sift_f2_vac_output_budget:
        crate::f2::storage::compact::runner::vac::run_api::sift_f2_vac_output_budget,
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
        unsafe {
            crate::f2::storage::compact::vac_req_seal::sift_f2_vac_settle_or_seal_parts(
                crate::f2::storage::compact::vac_req_seal::SiftF2VacSettleOrSealPartsArgs {
                    rel,
                    cand,
                    all,
                    gens,
                    ngens,
                    settle_dv,
                    dv_horizon,
                    seal_hc,
                    prechecked: prechecked.cast(),
                    nprechecked,
                },
            )
        }
    },
    sift_f2_vac_stage_chunk:
        crate::f2::storage::compact::runner::vac::run_api::sift_f2_vac_stage_chunk,
    sift_f2s_bridge_needed:
        crate::f2::storage::compact::runner::vac::run_api::sift_f2s_bridge_needed,
    sift_f2s_bridge_prune:
        crate::f2::storage::compact::runner::vac::maint_api::sift_f2s_bridge_prune,
    sift_maint_window: crate::f2::storage::compact::runner::vac::par_api::sift_maint_window,
    sift_manifest_read_parts:
        crate::f2::storage::compact::runner::vac::run_api::sift_manifest_read_parts,
};
