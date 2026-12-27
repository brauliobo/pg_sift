#![forbid(unsafe_code)]

use std::collections::HashMap;

use sift_f2_preagg::assemble::assemble_section;
use sift_f2_preagg::delta_exec::{DeltaRowVals, SubtractReads, subtract_granule_cells};
use sift_f2_preagg::distinct::{DistinctSet, decode_int_distinct};
use sift_f2_preagg::path::{
    ColDef, ColSchema, ColStore, ColType, MeasureFn, PreaggPathMeasure, PreaggPathSpec,
    validate_paths,
};
use sift_f2_preagg::reader::{PartDict, PreaggPartReader};
use sift_f2_preagg::soa::pack::SoaPackOptions;
use sift_f2_preagg::spec::{
    SIFT_DATEBIN_DAY, SIFT_DATEBIN_MONTH, SIFT_DATEBIN_QUARTER, SIFT_DATEBIN_YEAR, date_month,
    month_first_day, trunc_refines, trunc_value,
};
use sift_f2_preagg::wire::{
    DimKind, MeasKind, PreaggCell, PreaggCubeDesc, PreaggSketchSpec, SIFT_PAG_HAS_PACKED_DIST,
    SIFT_PCUBE_ELEMENTS, SIFT_PCUBE_LIST, SIFT_PCUBE_PER_FACT, SketchKind,
};
use sift_sketches::{Hll, Kll};

#[test]
fn subtract_per_fact_overflowing_float_mean() {
    let mut cd = PreaggCubeDesc {
        ndims: 1,
        nmeasures: 1,
        flags: SIFT_PCUBE_ELEMENTS | SIFT_PCUBE_LIST | SIFT_PCUBE_PER_FACT,
        max_groups_per_gran: 64,
        ..PreaggCubeDesc::default()
    };
    cd.dim_leaf[0] = 1;
    cd.dim_kind[0] = DimKind::Int64 as u8;
    cd.meas_leaf[0] = 2;
    cd.meas_kind[0] = MeasKind::F8 as u8;

    let mut cell = PreaggCell::empty_for_cube(&cd);
    cell.hdr.row_count = 3;
    cell.hdr.keys[0] = 7;
    cell.fact_count = 1;
    for _ in 0..3 {
        cell.measures[0].add_f8(1.5e308, false);
    }
    cell.fact_measures[0].add_f8(1.5e308, false);

    let mut cells = vec![cell];
    let dims = [7i64, 7, 7];
    let dnull = [false, false, false];
    let elems = [1.5e308f64, 1.5e308, 1.5e308];
    let mnull = [false, false, false];
    let mut rv = DeltaRowVals {
        dim_i64: [None; 16],
        dim_null: [None; 16],
        dim_str: [const { None }; 16],
        dict: [const { None }; 16],
        meas_i64: [None; 16],
        meas_f64: [None; 16],
        meas_null: [None; 16],
        dist_i64: [None; 8],
        dist_null: [None; 8],
        enum_str: None,
    };
    rv.dim_i64[0] = Some(&dims);
    rv.dim_null[0] = Some(&dnull);
    rv.meas_f64[0] = Some(&elems);
    rv.meas_null[0] = Some(&mnull);

    let mut edim = [false; 16];
    edim[0] = true;
    let mut emeas = [false; 16];
    emeas[0] = true;
    let reads = SubtractReads {
        meas: 1,
        per_fact: true,
        ..SubtractReads::default()
    };

    let res = subtract_granule_cells(
        &cd,
        &mut cells,
        &rv,
        &[0u16],
        Some(&[0u32, 3u32]),
        &edim,
        &emeas,
        [false; 8],
        false,
        &reads,
        0,
        |_| None,
    );
    assert!(res.is_some(), "subtracting [1.5e308 x3] must not overflow");
    assert_eq!(cells[0].fact_count, 0);
    assert_eq!(cells[0].hdr.row_count, 0);
}
