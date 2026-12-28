pub mod lane;
pub mod live;
pub mod live2;
pub mod live_repair;
pub mod ops;
pub mod write;
#[unsafe(no_mangle)]
pub static sift_vtbl_f1_lane: sift_pg_base::FnTable<7> = sift_pg_base::FnTable([
    lane::sift_lane_init_page as *const (),
    lane::sift_lane_npages as *const (),
    write::sift_lane_alter_refuse as *const (),
    write::sift_lane_grow as *const (),
    write::sift_lane_lock_tail as *const (),
    write::sift_lane_read_header as *const (),
    write::sift_lane_read_locked as *const (),
]);
