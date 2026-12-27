pub mod card_mstats;
pub mod card_shm;
pub mod colstat;
pub mod synopsis;
#[unsafe(no_mangle)]
pub static sift_vtbl_f2_agg_stats: sift_pg_base::FnTable<15> = sift_pg_base::FnTable([
    colstat::sift_agg_colstat_forget as *const ::core::ffi::c_void,
    colstat::sift_agg_vet_f2_row as *const ::core::ffi::c_void,
    colstat::sift_agg_vis_ask_index_ver as *const ::core::ffi::c_void,
    colstat::sift_agg_vis_fence as *const ::core::ffi::c_void,
    colstat::sift_agg_vis_free as *const ::core::ffi::c_void,
    colstat::sift_agg_vis_init as *const ::core::ffi::c_void,
    colstat::sift_agg_vis_open as *const ::core::ffi::c_void,
    colstat::sift_agg_vis_part as *const ::core::ffi::c_void,
    colstat::sift_agg_vis_part_all_visible as *const ::core::ffi::c_void,
    colstat::sift_agg_vis_part_settled as *const ::core::ffi::c_void,
    colstat::sift_agg_vis_part_visible as *const ::core::ffi::c_void,
    colstat::sift_agg_vis_range_all_visible as *const ::core::ffi::c_void,
    colstat::sift_agg_vis_set_sparse as *const ::core::ffi::c_void,
    synopsis::sift_col_plan_synopsis_refresh as *const ::core::ffi::c_void,
    synopsis::sift_col_plan_synopsis_stats as *const ::core::ffi::c_void,
]);
