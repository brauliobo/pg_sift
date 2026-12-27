//! Direct crate-internal Rust calls into `execution_kernels` / `agg1_exec_ffi` for `agg_pwt_ffi`.
//! Replaces C `SIFT_RS_CALL` bounce wrappers from retired `agg_exec_leaf_api.c`.

use core::ffi::c_int;
use sift_host::SiftError;

use crate::group::abi::CSiftAggGroup;
pub(crate) use crate::win::partsort_exec::sift_win_partsort_open;

pub(crate) use crate::group::cells::native_group_table_only as group_table_only;
pub(crate) use crate::leaf::grp_compact::{
    group_sets_settle_rs as group_sets_settle, group_sets_unfold_rs as group_sets_unfold,
    sift_rs_group_compact_flush as group_compact_flush,
};
pub unsafe fn group_reset_state(g: *mut CSiftAggGroup, mode: u32) -> Result<(), SiftError> {
    unsafe { crate::spill::group::native_group_reset_state(g.cast(), mode as c_int) }
}
pub unsafe fn group_spill_if_over(g: *mut CSiftAggGroup) -> Result<(), SiftError> {
    unsafe { crate::spill::group_ops::native_group_spill_if_over(g.cast()) }
}
pub(crate) use crate::group::ext::{group_ext_merge, group_ext_merge_text};

pub(crate) use crate::spill::group::group_keys_put;

pub(crate) use crate::spill::group::group_keys_take;

pub(crate) use crate::group::dist::group_dist_dict_drain;
pub(crate) use crate::group::dist_fused::group_dist_fused_merge_batch;
pub(crate) use crate::group::dist_ops::{
    group_dist_add, group_dist_add_dkey, group_dist_count, group_dist_gflat_flush,
};
pub(crate) use crate::group::dist_tiered::{group_dist_flush_set, group_dist_tiered_finish};
pub(crate) use crate::leaf::dist_rows::group_dist_put_slot_prefix;
pub(crate) use crate::topn::topk_run::{
    sift_rs_topk_run_finish as sift_agg_topk_run_finish,
    sift_rs_topk_run_new as sift_agg_topk_run_new, sift_rs_topk_run_next as sift_agg_topk_run_next,
};

pub(crate) use crate::topn::topk_run::sift_rs_topk_run_offer_groups as sift_agg_topk_run_offer_groups;
