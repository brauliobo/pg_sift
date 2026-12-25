use sift_f2_preagg::delta_exec::normalize_dim_values;
use sift_f2_preagg::freshness::{
    PackedDv, PartState, RecordSource, SIFT_DERIVED_BATCH_CD, SIFT_DERIVED_LOOKUP_STAMPS,
    SIFT_DERIVED_SRC_PATCHED, check_packed_dv, record_reusable,
};
use sift_f2_preagg::merge_plan::SIFT_DERIVED_BATCH_DV;
use sift_f2_preagg::merge_runs_exec::SIFT_DERIVED_UNSETTLED_DV;
use sift_f2_preagg::wire::DimKind;

fn rec(flags: u32, src_dv_gen: u64, src_ndead: u32) -> RecordSource {
    RecordSource {
        flags,
        src_gen: 7,
        src_dv_gen,
        src_ndead,
    }
}

fn part(has_dv: bool, dv_settled: bool, patched: bool) -> PartState {
    PartState {
        has_dv,
        dv_settled,
        dv_gen: 3,
        ndead: 5,
        patched,
    }
}

#[test]
fn record_reuse_follows_source_state() {
    let clean = part(false, false, false);
    let settled = part(true, true, false);
    let unsettled = part(true, false, false);
    let cases = [
        (rec(0, 0, 0), clean, false, true),
        (rec(0, 3, 5), settled, false, true),
        (rec(0, 3, 4), settled, false, false),
        (rec(0, 2, 5), settled, false, false),
        (rec(SIFT_DERIVED_UNSETTLED_DV, 3, 0), unsettled, false, true),
        (rec(0, 3, 0), unsettled, false, false),
        (rec(SIFT_DERIVED_LOOKUP_STAMPS, 3, 0), settled, false, true),
        (rec(SIFT_DERIVED_BATCH_CD, 0, 0), clean, false, false),
        (
            rec(SIFT_DERIVED_SRC_PATCHED, 9, 9),
            part(false, false, true),
            true,
            true,
        ),
        (
            rec(SIFT_DERIVED_SRC_PATCHED, 0, 0),
            part(false, false, true),
            false,
            false,
        ),
        (rec(SIFT_DERIVED_SRC_PATCHED, 0, 0), clean, true, false),
    ];
    for (i, (record, state, global, want)) in cases.into_iter().enumerate() {
        assert_eq!(record_reusable(record, state, global), want, "case {i}");
    }
}

fn header(part_gen: u64, dv_gen: u64, ndead: u64, flags: u16) -> Vec<u8> {
    let mut h = vec![0u8; 72];
    h[6..8].copy_from_slice(&flags.to_ne_bytes());
    h[12..16].copy_from_slice(&4u32.to_ne_bytes());
    h[16..24].copy_from_slice(&part_gen.to_ne_bytes());
    h[24..32].copy_from_slice(&dv_gen.to_ne_bytes());
    h[48..56].copy_from_slice(&ndead.to_ne_bytes());
    h[56..60].copy_from_slice(&1u32.to_ne_bytes());
    h
}

#[test]
fn packed_dv_header_verdicts() {
    let good = header(7, 3, 5, 1 << 1);
    let older = header(7, 2, 4, 1 << 1);
    let unsettled_flag = header(7, 3, 5, 0);
    let delta_tail = header(7, 3, 5, (1 << 1) | (1 << 3));
    let other_part = header(8, 3, 5, 1 << 1);
    let batch = rec(SIFT_DERIVED_BATCH_DV, 3, 5);
    let cases: [(RecordSource, bool, Option<&[u8]>, PackedDv); 10] = [
        (rec(0, 3, 5), false, Some(&good), PackedDv::Present),
        (rec(0, 3, 5), false, Some(&older), PackedDv::InvalidHeader),
        (batch, false, Some(&older), PackedDv::Present),
        (batch, false, None, PackedDv::Absent),
        (rec(0, 3, 5), false, None, PackedDv::InvalidHeader),
        (rec(0, 0, 0), true, Some(&good), PackedDv::Absent),
        (
            rec(SIFT_DERIVED_UNSETTLED_DV, 3, 0),
            false,
            Some(&good),
            PackedDv::UnsettledStored,
        ),
        (
            rec(0, 3, 5),
            false,
            Some(&unsettled_flag),
            PackedDv::InvalidHeader,
        ),
        (
            rec(0, 3, 5),
            false,
            Some(&delta_tail),
            PackedDv::InvalidHeader,
        ),
        (
            rec(0, 3, 5),
            false,
            Some(&other_part),
            PackedDv::InvalidHeader,
        ),
    ];
    for (i, (record, slice, sec, want)) in cases.into_iter().enumerate() {
        assert_eq!(
            check_packed_dv(record, slice, sec, 4, 100),
            want,
            "case {i}"
        );
    }
}

#[test]
fn dim_values_become_cube_keys() {
    let mut vals = [9, 9];
    let mut nulls = [true, false];
    assert!(normalize_dim_values(
        DimKind::NullFlag,
        &mut vals,
        &mut nulls
    ));
    assert_eq!((vals, nulls), ([0, 1], [false, false]));

    let mut vals = [0, i64::MAX];
    let mut nulls = [false, true];
    assert!(normalize_dim_values(DimKind::Month, &mut vals, &mut nulls));
    assert_eq!(vals[1], i64::MAX);
    assert!(!normalize_dim_values(
        DimKind::Month,
        &mut [i64::MAX],
        &mut [false]
    ));

    let mut vals = [123];
    assert!(normalize_dim_values(
        DimKind::Int64,
        &mut vals,
        &mut [false]
    ));
    assert_eq!(vals, [123]);
}
