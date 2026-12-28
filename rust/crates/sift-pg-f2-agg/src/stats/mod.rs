pub mod card_mstats;
pub mod card_shm;
pub mod colstat;
pub mod synopsis;
#[unsafe(no_mangle)]
pub static sift_vtbl_f2_agg_stats: sift_pg_base::FnTable<15> = sift_pg_base::FnTable([
    colstat::sift_agg_colstat_forget as *const (),
    colstat::sift_agg_vet_f2_row as *const (),
    colstat::sift_agg_vis_ask_index_ver as *const (),
    colstat::sift_agg_vis_fence as *const (),
    colstat::sift_agg_vis_free as *const (),
    colstat::sift_agg_vis_init as *const (),
    colstat::sift_agg_vis_open as *const (),
    colstat::sift_agg_vis_part as *const (),
    colstat::sift_agg_vis_part_all_visible as *const (),
    colstat::sift_agg_vis_part_settled as *const (),
    colstat::sift_agg_vis_part_visible as *const (),
    colstat::sift_agg_vis_range_all_visible as *const (),
    colstat::sift_agg_vis_set_sparse as *const (),
    synopsis::sift_col_plan_synopsis_refresh as *const (),
    synopsis::sift_col_plan_synopsis_stats as *const (),
]);
