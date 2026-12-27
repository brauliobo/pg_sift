use sift_abi::format::SIFT_PART_FLAG_UNFROZEN;
use sift_f2_derived::retention::{PartAge, newest_xid, positions, vblock_span};

#[test]
fn listed_generations_map_to_positions() {
    assert_eq!(positions([5, 7, 9].into_iter(), &[9, 5]), vec![2, 0]);
}

#[test]
fn newest_id_counts_writers_only_of_unfrozen_parts() {
    let frozen = PartAge {
        max_xid: 90,
        dv_max_xid: 3,
        ..PartAge::default()
    };
    let unfrozen = PartAge {
        flags: SIFT_PART_FLAG_UNFROZEN as u16,
        max_xid: 40,
        ..PartAge::default()
    };
    assert_eq!(newest_xid([frozen, unfrozen].into_iter()), 40);
    assert_eq!(newest_xid([PartAge::default()].into_iter()), 0);
}

#[test]
fn only_parts_with_table_rows_have_a_vblock_span() {
    let rows = PartAge {
        tid_min: (2 << 16) | 1,
        tid_max: (5 << 16) | 3,
        ..PartAge::default()
    };
    assert_eq!(vblock_span(rows), Some((2, 5)));
    assert_eq!(vblock_span(PartAge::default()), None);
}
