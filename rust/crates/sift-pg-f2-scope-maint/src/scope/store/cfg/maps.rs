#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub static sift_test_scope_no_dsets: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);
pub(crate) use super::rt::{
    sift_f2b_hook_cfg_kept as kept, sift_f2b_hook_cfg_measure_leaf as sift_f2s_measure_leaf,
    sift_f2b_hook_cfg_plain_leaf as sift_f2s_plain_leaf, sift_f2b_hook_cfg_ring_kind as sift_f2s_ring_kind,
};
pub(crate) use crate::scope::store::cfg::rt::{
    sift_f2b_hook_cfg_attrs_run as sift_rs_f2b_cfg_attrs, sift_f2b_hook_cfg_build as sift_rs_f2b_cfg,
    sift_f2b_hook_cfg_measure_cuts as sift_f2s_measure_cuts, sift_f2b_hook_cfg_options_run as sift_rs_f2b_cfg_options,
    sift_f2b_hook_cfg_predicate_col as sift_rs_f2b_predicate_col,
    sift_f2b_hook_cfg_validate_opt as sift_rs_f2b_cfg_validate_opt,
};
pub(crate) use crate::scope::store::cfg::rt::{
    sift_f2b_hook_cfg_key_order_leaf as sift_f2s_key_order_leaf,
    sift_f2b_hook_cfg_measure_option as sift_f2s_measure_option, sift_f2b_hook_cfg_nscopes as sift_f2s_nscopes,
    sift_f2b_hook_cfg_supported as sift_f2s_supported,
};
/* ---- 2. map_meas.c ---- */
pub(crate) use crate::scope::store::mm_count_rt::{
    sift_f2b_hook_mm_append as sift_rs_f2b_maps_append, sift_f2b_hook_mm_count as sift_rs_f2b_maps_count,
    sift_f2b_hook_mm_from_p1 as sift_rs_f2b_maps_from_p1, sift_f2b_hook_mm_granule_elems as sift_rs_f2b_granule_elems,
    sift_f2b_hook_mm_infer as sift_rs_f2b_maps_infer, sift_f2b_hook_mm_part_exact as sift_rs_f2b_map_part_exact,
    sift_f2b_hook_mm_pick as sift_rs_f2b_maps_pick, sift_f2b_hook_mm_slot_complete as sift_rs_f2b_maps_slot_complete,
    sift_f2b_hook_mm_want as sift_rs_f2b_maps_want,
};
pub(crate) use crate::scope::store::mm_rt::{
    sift_f2b_hook_mm_bind as sift_f2s_bind_maps, sift_f2b_hook_mm_bind_from as sift_f2s_maps_bind_from,
    sift_f2b_hook_mm_cuts_match as sift_f2s_map_cuts_match, sift_f2b_hook_mm_of as sift_f2s_maps_of,
};
pub(crate) use crate::scope::store::mm_rt::{
    sift_f2b_hook_mm_match as sift_f2s_maps_match, sift_f2b_hook_mm_sort as sift_rs_f2b_maps_sort,
    sift_f2b_hook_mm_sort_put as sift_rs_f2b_maps_sort_put,
};
pub(crate) use crate::scope::store::mm_rt::{
    sift_f2b_hook_mm_possible as sift_f2s_maps_possible, sift_f2b_hook_mm_reads as sift_f2s_map_reads,
};
sift_pg_base::pg_plain_fns! {
    pub sift_f2s_kept(store: *const sift_pg_table::types::CSiftF2Store, sp: *const core::ffi::c_void, leaf: i32,) -> bool => { kept(&*store.cast(), sp.cast::<crate::scope::store::cfg::structs::CScopeKeyDecl>().as_ref(), leaf) };
}
