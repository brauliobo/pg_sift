use sift_f2_preagg::quantile_walk::{
    PSK_KLL, global_covers, is_global_member, record_exact, sketch_column,
};
use sift_f2_preagg::wire::SIFT_PCUBE_ELEMENTS;
use sift_f2_wire::caps::{SIFT_DERIVED_GLOBAL_MEMBER, SIFT_DERIVED_HAS_WHERE_EXC};

#[test]
fn the_quantile_sketch_of_a_leaf_is_found_in_a_row_cube_only() {
    let sketches = [(2, PSK_KLL - 1), (2, PSK_KLL), (3, PSK_KLL)];
    assert_eq!(sketch_column(0, sketches.into_iter(), 2), Some(1));
    assert_eq!(sketch_column(0, sketches.into_iter(), 4), None);
    assert_eq!(
        sketch_column(SIFT_PCUBE_ELEMENTS, sketches.into_iter(), 2),
        None
    );
}

#[test]
fn only_untouched_records_and_full_rollups_answer() {
    assert!(record_exact(1, 0, 0, 0));
    for (derived, dv, dead, flags) in [
        (0, 0, 0, 0),
        (1, 1, 0, 0),
        (1, 0, 1, 0),
        (1, 0, 0, SIFT_DERIVED_HAS_WHERE_EXC),
    ] {
        assert!(!record_exact(derived, dv, dead, flags));
    }
    assert!(is_global_member(SIFT_DERIVED_GLOBAL_MEMBER) && !is_global_member(0));
    assert!(global_covers(2, 2, 9, 9) && !global_covers(1, 2, 9, 9) && !global_covers(2, 2, 8, 9));
}
