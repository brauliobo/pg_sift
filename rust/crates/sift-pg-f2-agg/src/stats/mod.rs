pub mod card_mstats;
pub mod card_shm;
pub mod colstat;
pub mod synopsis;
pub mod vis;
#[unsafe(no_mangle)]
pub static sift_vtbl_f2_agg_stats: sift_pg_base::FnTable<10> = sift_pg_base::FnTable([
    colstat::sift_agg_colstat_forget as *const (),
    vis::sift_agg_vis_ask_index_ver as *const (),
    vis::sift_agg_vis_fence as *const (),
    vis::sift_agg_vis_free as *const (),
    vis::sift_agg_vis_init as *const (),
    vis::sift_agg_vis_part_settled as *const (),
    vis::sift_agg_vis_part_visible as *const (),
    vis::sift_agg_vis_range_all_visible as *const (),
    vis::sift_agg_vis_set_sparse as *const (),
    synopsis::sift_col_plan_synopsis_refresh as *const (),
]);
