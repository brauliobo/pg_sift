//! Unit tests for the counts of a packed aggregate spec.

use sift_col_am::spec_pack::{
    PackSpecCoreIntsArgs, SpecBin, SpecCol, SpecFunc, SpecPart, pack_spec_core_ints, spec_unpack_counts,
};

fn packed() -> Vec<i32> {
    pack_spec_core_ints(PackSpecCoreIntsArgs {
        relid: 1,
        is_table: false,
        keys: &[SpecCol::default(), SpecCol::default()],
        aggs: &[],
        set_masks: &[1, 2, 3],
        funcs: &[SpecFunc::default()],
        fcols: &[SpecCol::default()],
        bins: &[SpecBin::default()],
        parts: &[SpecPart { relid: 5, is_table: false }, SpecPart { relid: 6, is_table: true }],
        tail: &[0; 11],
        tid_lo: 0,
        tid_hi: 0,
        dtail: &[0; 7],
    })
}

#[test]
fn counts_of_a_packed_spec_are_read_back() {
    assert_eq!(spec_unpack_counts(&packed()).unwrap(), [2, 0, 3, 1, 2]);
}

#[test]
fn an_invalid_count_is_an_error() {
    let good = packed();
    let sets = 4 + 2 * 11;
    assert_eq!(good[sets], 3);
    for at in [1, 2, sets] {
        for bad in [-1, i32::MIN, i32::MAX] {
            let mut ints = good.clone();
            ints[at] = bad;
            assert!(spec_unpack_counts(&ints).is_err(), "{at} {bad}");
        }
    }
    for len in 0..=sets {
        assert!(spec_unpack_counts(&good[..len]).is_err(), "{len}");
    }
}
