//! Mass live C-ABI cutover for `src/col/granule/`,
//! `src/col/skip/`, `src/col/f2/{part,tid,l0,del,uniq,rowbuf,gbuf,build,compact,vacuum,drop,tier,(root)}/`,
//! And `src/core/f2/`, backed by `sift-granule` and `sift-f2-{fsm,manifest,part,l0,compact,tier}`.

pub mod abi;
pub mod abi_structs;
pub mod build_tier_anchor_ffi;
pub mod compact_core_ffi;
pub mod compact_corr_row_ffi;
pub mod compact_dict_ffi;
pub mod compact_digest_ffi;
pub mod compact_exec_ffi;
pub mod compact_sink_ffi;
pub mod compact_walk_api;
pub mod delta_reader_api;
pub mod f2_cache_ffi;
pub mod f2_check_ffi;
pub mod f2_defaults_ffi;
pub mod f2_journal_ffi;
pub mod f2_meta_plan_ffi;
pub mod f2_ops_api;
pub mod f2_root_dml_ffi;
pub mod f2_root_ffi;
pub mod f2_root_host;
pub mod f2_root_maint_ffi;
pub mod f2_root_plan_ffi;
pub mod f2_root_rel_ffi;
pub mod f2_root_scan_ffi;
pub mod f2_storage_api;
pub mod f2_storage_scope_api;
pub mod f2_tail_ffi;
pub mod granule_abi;
pub mod granule_codes_ffi;
pub mod granule_core_ffi;
pub mod granule_frame_ffi;
pub mod granule_fsst_ffi;
pub mod granule_promo_ffi;
pub mod granule_put_ffi;
pub mod granules_api;
pub mod hybrid_dict_ffi;
pub mod hybrid_emit_ffi;
pub mod hybrid_exec_ffi;
pub mod hybrid_ops_ffi;
pub mod hybrid_splice_ffi;
pub mod l0_batch_codec_ffi;
pub mod l0_gc_retire_ffi;
pub mod marks_ffi;
pub mod part_agg_totals_ffi;
pub mod part_granule_state_ffi;
pub mod part_packed_ffi;
pub mod part_pin_scan_ffi;
pub mod part_preferred_ffi;
pub mod part_sec_comp_ffi;
pub mod part_vis_ffi;
pub mod pg_prims;
pub mod point_dir_ffi;
pub mod prune_ffi;
pub mod pull_prune_ffi;
pub mod skip_build_ffi;
pub mod skip_probe_ffi;
pub mod stor_pg;
#[cfg(feature = "testing")]
pub mod test_sql;
pub mod tid_ffi;
pub mod trampolines_api;
pub mod vac_orch_ffi;
pub mod vac_req_seal_ffi;
pub mod vac_run_ffi;
pub mod view_api;
pub mod xform_batch_ffi;
pub mod xform_capture_ffi;
pub mod xform_draft_ffi;
pub mod xform_gc_ffi;
pub mod xform_log_ffi;
pub mod xform_ops_ffi;
pub mod xform_resolve_api;
pub mod xform_root_cache_ffi;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_compact::visit::CompactVisit;
use sift_host::SiftError;

#[cfg(feature = "testing")]
unsafe extern "C" {
    fn sift_compact_phase_visit(visit: core::ffi::c_int);
}

#[inline]
pub(crate) fn compact_visit(visit: CompactVisit) {
    #[cfg(feature = "testing")]
    // SAFETY: pure counter increment under `SIFT_TESTING`, never throws.
    unsafe {
        sift_compact_phase_visit(visit as core::ffi::c_int);
    }
    #[cfg(not(feature = "testing"))]
    let _ = visit;
}

#[inline]
pub(crate) fn corrupt_err(msg: impl Into<String>) -> SiftError {
    SiftError::CorruptIndex {
        msg: msg.into(),
        detail: String::new(),
    }
}

#[inline]
pub(crate) fn corrupt_data_err(msg: impl Into<String>) -> SiftError {
    SiftError::CorruptData {
        msg: msg.into(),
        detail: String::new(),
    }
}

#[inline]
pub(crate) fn limit_err(msg: impl Into<String>, hint: impl Into<String>) -> SiftError {
    SiftError::Limit {
        msg: msg.into(),
        detail: String::new(),
        hint: hint.into(),
    }
}

#[inline]
pub(crate) fn invalid_err(msg: impl Into<String>) -> SiftError {
    SiftError::InvalidParam { msg: msg.into() }
}

#[inline]
pub(crate) fn unsupported_err(msg: impl Into<String>, hint: impl Into<String>) -> SiftError {
    SiftError::Unsupported {
        msg: msg.into(),
        detail: String::new(),
        hint: hint.into(),
    }
}

#[inline]
pub(crate) fn oom_err() -> SiftError {
    SiftError::Oom {
        msg: "out of memory".to_owned(),
        hint: String::new(),
    }
}

#[inline]
pub(crate) fn err_from_buf(st: SiftStatus, eb: &SiftErrBuf) -> SiftError {
    crate::guard::err_from_buf(st, eb)
}

#[inline]
pub(crate) fn check_eb(st: SiftStatus, eb: &SiftErrBuf) -> Result<(), SiftError> {
    if st == SiftStatus::Ok {
        Ok(())
    } else {
        Err(err_from_buf(st, eb))
    }
}
