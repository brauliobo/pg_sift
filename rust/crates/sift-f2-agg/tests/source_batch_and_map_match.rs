//! Kernels of the aggregate source (`bridge.c`) and of the map members (`member.c`).

use core::cmp::Ordering;

use sift_f2_agg::scan::map_match::{MapRows, MapSlice, NO_ELEM, dict_code};
use sift_f2_agg::scan::source_batch::{
    BoundTest, IntZone, SortCell, UnscaledNumber, bound_tests, cmp_sort_cells, cover_valid,
    fill_valid, fill_values, mark_numeric_nans, zone_excludes,
};

#[test]
fn a_batch_column_keeps_values_and_blanks_nulls_across_words() {
    let isnull = [false, true, false];
    let mut valid = [0u64; 2];
    fill_valid(&mut valid, 63, &isnull);
    assert_eq!(valid, [1 << 63, 1 << 1]);

    let mut out = [7i32; 3];
    fill_values(&mut out, &isnull, |j| {
        assert_ne!(j, 1, "a NULL row has no value to read");
        j as i32 + 10
    });
    assert_eq!(out, [10, 0, 12]);
}

#[test]
fn numeric_nulls_tagged_unsure_are_nans_and_tagged_numbers_are_refused() {
    let mut nan = [0u64];
    let tags = [8u8, 8, 0];
    let any = mark_numeric_nans(&mut nan, 2, &[true, false, true], &tags, 2, 8);
    assert_eq!((any, nan[0]), (Ok(true), 1 << 2));
    let err = mark_numeric_nans(&mut nan, 0, &[true], &[2], 2, 8);
    assert_eq!(err, Err(UnscaledNumber));
}

#[test]
fn zones_exclude_only_what_the_bounds_cannot_hold() {
    let zone = IntZone {
        min: 10,
        max: 20,
        nnull: 0,
        unbounded: false,
    };
    let all_null = IntZone { nnull: 5, ..zone };
    let unbounded = IntZone {
        unbounded: true,
        ..zone
    };
    for (z, lo, hi, excluded) in [
        (zone, Some(21), None, true),
        (zone, Some(20), None, false),
        (zone, None, Some(9), true),
        (zone, None, Some(10), false),
        (all_null, None, None, true),
        (unbounded, Some(21), None, false),
    ] {
        assert_eq!(zone_excludes(z, lo, hi, 5), excluded, "{z:?} {lo:?} {hi:?}");
    }
}

#[test]
fn the_cover_widens_to_valid_values_only() {
    let mut range = None;
    cover_valid(&[5, -100, 9], &[0b101], &mut range);
    assert_eq!(range, Some((5, 9)));
    cover_valid(&[-1], &[0b1], &mut range);
    assert_eq!(range, Some((-1, 9)));
}

#[test]
fn merged_rows_order_like_the_keys_of_a_part() {
    use SortCell::{Bytes, Float, Int, Null};
    for (a, b, order) in [
        (Null, Null, Ordering::Equal),
        (Null, Int(i64::MAX), Ordering::Greater),
        (Int(-1), Int(1), Ordering::Less),
        (Float(f64::NAN), Float(f64::INFINITY), Ordering::Greater),
        (Float(-0.0), Float(0.0), Ordering::Equal),
        (Bytes(b"ab"), Bytes(b"abc"), Ordering::Less),
        (Bytes(b"b"), Bytes(b"abc"), Ordering::Greater),
    ] {
        assert_eq!(cmp_sort_cells(a, b), order, "{a:?} {b:?}");
    }
}

#[test]
fn a_bound_tests_null_then_lower_then_upper() {
    let tests: Vec<_> = bound_tests(true, Some(1), Some(2)).collect();
    assert_eq!(
        tests,
        [
            BoundTest::IsNull,
            BoundTest::AtLeast(1),
            BoundTest::AtMost(2)
        ]
    );
    assert_eq!(bound_tests(false, None, None).count(), 0);
}

#[test]
fn a_map_member_takes_the_first_element_of_its_key_in_each_row() {
    // Row 0: keys [b, a, a]; row 1: NULL map; row 2: an unheld key then b; row 3: not selected.
    let keys = ["b", "a", "a", "", "b", "a"];
    let rows = MapRows {
        parent_null: &[false, true, false, false],
        offsets: &[0, 3, 3, 5, 6],
        key_null: &[false, false, false, true, false, false],
    };
    let (mut elem, mut lost, mut elems) = ([7u32; 4], [false; 4], [0u16; 4]);
    let mut out = MapSlice {
        elem: &mut elem,
        lost: &mut lost,
        elems: &mut elems,
    };
    let found = rows.match_keys(0, &[0b0111], true, &mut out, |e| keys[e] == "a");
    assert_eq!((found.n_elems, found.any), (1, true));
    assert_eq!(elems[0], 1);
    assert_eq!(elem, [1, 7, NO_ELEM, 7]);
    assert_eq!(lost, [false, false, true, false]);
}

#[test]
fn a_key_test_collects_no_elements() {
    let rows = MapRows {
        parent_null: &[false],
        offsets: &[0, 1],
        key_null: &[false],
    };
    let (mut elem, mut lost, mut elems) = ([0u32], [false], [0u16]);
    let mut out = MapSlice {
        elem: &mut elem,
        lost: &mut lost,
        elems: &mut elems,
    };
    let found = rows.match_keys(0, &[1], false, &mut out, |_| true);
    assert_eq!((found.n_elems, found.any, elem[0]), (0, false, 0));
}

#[test]
fn a_dictionary_names_its_code_by_exact_bytes() {
    let off = [0, 2, 2, 5];
    let bytes = b"abcde";
    assert_eq!(dict_code(&off, bytes, b"ab"), Some(0));
    assert_eq!(dict_code(&off, bytes, b""), Some(1));
    assert_eq!(dict_code(&off, bytes, b"cde"), Some(2));
    assert_eq!(dict_code(&off, bytes, b"cd"), None);
}
