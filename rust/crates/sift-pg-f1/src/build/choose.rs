use core::ffi::{c_char, c_int};
pub use sift_f1_col::build_choose::{
    clamp_us as sift_rs_bld_clamp_us, heap_floor_us as sift_rs_bld_heap_floor_us,
    key_type_ordered as sift_rs_bld_key_type_ordered, old_us as sift_rs_bld_old_us,
};

pub fn sift_rs_bld_choose_source(
    old_serves: bool,
    old_us_in: f64,
    has_btree: bool,
    btree_us_in: f64,
    heap_us_in: f64,
    no_room: bool,
) -> c_int {
    #[cfg(feature = "testing")]
    let (old_f, bt_f, mut_id) = {
        use core::sync::atomic::Ordering;
        (
            crate::build::SIFT_TEST_COL_FROM_INDEX_FORCED.load(Ordering::Relaxed),
            crate::build::sift_test_col_build_btree.load(Ordering::Relaxed) > 0,
            crate::build::sift_test_col_choose_mutant.load(Ordering::Relaxed),
        )
    };
    #[cfg(not(feature = "testing"))]
    let (old_f, bt_f, mut_id) = (false, false, 0);
    sift_f1_col::build_choose::choose_source(
        old_serves,
        old_us_in,
        has_btree,
        btree_us_in,
        heap_us_in,
        no_room,
        old_f,
        bt_f,
        mut_id,
    )
}

pub fn sift_rs_bld_new_layout_refusal(format_minor: c_int, nscope: c_int, nconn: c_int) -> *const c_char {
    if format_minor != crate::root::am::SIFT_COL_FORMAT_MINOR {
        return c"another column format minor is asked for".as_ptr();
    }
    if nscope > 0 {
        return c"the index has a scope".as_ptr();
    }
    if nconn > 0 {
        return c"the index has connections".as_ptr();
    }
    core::ptr::null()
}
