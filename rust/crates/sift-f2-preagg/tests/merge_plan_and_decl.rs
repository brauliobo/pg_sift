//! Unit tests for `sift-f2-preagg::{merge_plan, decl}`:
//! - Relink run rewrite/slice eligibility & contiguous-run guard (Round-4 bug #1)
//! - NULL-safe dictionary lookup (Round-4 bug #2)
//! - Dictionary sort & k-way heap merge
//! - Cube & range write plans, carried-slice flags, selected-row filtering
//! - Safe `preagg` / `buckets` / cuts declaration parser & bucket validation.

#[test]
fn delta_exec_newly_dead_and_corr_apply_synopsis() {
    use sift_f2_preagg::corr_apply::synopsis_cube_wire_size;
    use sift_f2_preagg::delta_exec::{
        DeltaRowVals, SubtractReads, dv_granule_newly_dead, map_physical_columns, mark_subtract_cols,
        repatch_granule_cells,
    };
    use sift_f2_preagg::wire::{
        DimKind, MeasKind, PreaggCell, PreaggCubeDesc, PreaggMeasure, SIFT_PREAGG_MAX_DIMS, SIFT_PREAGG_MAX_DIST,
        SIFT_PREAGG_MAX_MEAS,
    };

    let mut rows = [0; 4];
    assert_eq!(dv_granule_newly_dead(&[1, 5], &[1, 3, 5, 7], 100, 15, &mut rows), Some(2));
    assert_eq!(rows[..2], [3, 7]);
    for (prior, cur, new) in [
        (&[][..], &[][..], Some(0)),
        (&[], &[2], Some(1)),
        (&[2], &[2], Some(0)),
        (&[2], &[], None),
        (&[1, 5], &[1], None),
        (&[1, 5], &[1, 7], None),
        (&[], &[1, 2, 3, 4, 5], None),
    ] {
        assert_eq!(dv_granule_newly_dead(prior, cur, 100, 15, &mut rows), new, "{prior:?} {cur:?}");
    }
    assert_eq!(dv_granule_newly_dead(&[], &[1, 2, 3], 100, 2, &mut rows), None);
    let mut phys = [false; 4];
    map_physical_columns(&[true, false, true], Some(&[2, 1, 0]), &mut phys);
    assert_eq!(phys, [true, false, true, false]);
    map_physical_columns(&[true, true, true], Some(&[-1, 9]), &mut phys);
    assert_eq!(phys, [true, false, true, false]);
    map_physical_columns(&[false, true], None, &mut phys);
    assert_eq!(phys, [true, true, true, false]);
    assert_eq!(synopsis_cube_wire_size(3, 2, 104 + 128, 104, 40, 48, 64), 64);
    assert_eq!(synopsis_cube_wire_size(1, 2, 104 + 80, 104, 40, 48, 64), 40);
    assert_eq!(synopsis_cube_wire_size(3, 2, 104 + 10, 104, 40, 48, 64), 0);

    let mut cd = PreaggCubeDesc { ndims: 1, nmeasures: 1, ..PreaggCubeDesc::default() };
    cd.dim_leaf[0] = 0;
    cd.dim_kind[0] = DimKind::Int64 as u8;
    cd.meas_leaf[0] = 1;
    cd.meas_kind[0] = MeasKind::Int64 as u8;

    let mut want = [false; 4];
    mark_subtract_cols(&cd, &SubtractReads { meas: 1, ..SubtractReads::default() }, &mut want);
    assert_eq!(want, [true, true, false, false]);

    let mut c = PreaggCell::empty_for_cube(&cd);
    c.hdr.row_count = 2;
    c.hdr.keys[0] = 42;
    c.measures[0] = PreaggMeasure::default_for_kind(MeasKind::Int64);
    c.measures[0].add_i64(10);
    c.measures[0].add_i64(20);
    let mut cells = vec![c];

    let dim_k = [42i64];
    let dim_n = [false];
    let old_m = [10i64];
    let old_mn = [false];
    let mut rv = DeltaRowVals {
        dim_i64: [None; SIFT_PREAGG_MAX_DIMS],
        dim_null: [None; SIFT_PREAGG_MAX_DIMS],
        dim_str: core::array::from_fn(|_| None),
        dict: core::array::from_fn(|_| None),
        meas_i64: [None; SIFT_PREAGG_MAX_MEAS],
        meas_f64: [None; SIFT_PREAGG_MAX_MEAS],
        meas_null: [None; SIFT_PREAGG_MAX_MEAS],
        dist_i64: [None; SIFT_PREAGG_MAX_DIST],
        dist_null: [None; SIFT_PREAGG_MAX_DIST],
        enum_str: None,
    };
    rv.dim_i64[0] = Some(&dim_k);
    rv.dim_null[0] = Some(&dim_n);
    rv.meas_i64[0] = Some(&old_m);
    rv.meas_null[0] = Some(&old_mn);
    assert!(repatch_granule_cells(&cd, &mut cells, &rv, 0, &[35], &[false]));
    assert_eq!(cells[0].measures[0].words[0], 55);
}
