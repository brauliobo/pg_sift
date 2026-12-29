use sift_f2_preagg::compact::rollup_fill;
use sift_f2_preagg::wire::{
    DimKind, PreaggCell, PreaggCubeDesc, PreaggGroupHdr, PreaggMeasure, SIFT_PREAGG_MAX_DIMS,
};

fn make_cube(ndims: u8, nmeasures: u8) -> PreaggCubeDesc {
    let mut cd = PreaggCubeDesc::default();
    cd.ndims = ndims;
    cd.nmeasures = nmeasures;
    for d in 0..usize::from(ndims) {
        cd.dim_leaf[d] = d as u16;
        cd.dim_kind[d] = DimKind::Int64 as u8;
    }
    cd
}

fn make_cell(keys: &[i64], dim_null_mask: u16, row_count: u64, sum: i64) -> PreaggCell {
    let mut key_arr = [0i64; SIFT_PREAGG_MAX_DIMS];
    for (i, &k) in keys.iter().enumerate() {
        key_arr[i] = k;
    }
    let mut m = PreaggMeasure::default();
    m.count_nonnull = row_count;
    m.words[0] = sum as u64;
    PreaggCell {
        hdr: PreaggGroupHdr {
            row_count,
            dim_null_mask,
            flags: 0,
            pad: 0,
            pad2: 0,
            keys: key_arr,
        },
        measures: vec![m],
        ..PreaggCell::default()
    }
}

#[test]
fn rollup_fill_with_empty_stored_projects_single_child_cells() {
    let rcd = make_cube(1, 1);
    let full = vec![
        make_cell(&[10, 100], 0b10, 5, 50),
        make_cell(&[30, 200], 0b00, 3, 90),
    ];
    let filled = rollup_fill(&rcd, &full, &[]).expect("rollup_fill must handle ns == 0");
    assert_eq!(filled.len(), 2);
    assert_eq!(filled[0].hdr.keys[0], 10);
    assert_eq!(filled[0].hdr.keys[1], 0);
    assert_eq!(filled[0].hdr.dim_null_mask, 0);
    assert_eq!(filled[0].hdr.row_count, 5);
    assert_eq!(filled[0].measures[0].words[0], 50);

    assert_eq!(filled[1].hdr.keys[0], 30);
    assert_eq!(filled[1].hdr.keys[1], 0);
    assert_eq!(filled[1].hdr.dim_null_mask, 0);
    assert_eq!(filled[1].hdr.row_count, 3);
    assert_eq!(filled[1].measures[0].words[0], 90);
}

#[test]
fn rollup_fill_empty_both_and_multi_child_missing_from_stored() {
    let rcd = make_cube(1, 1);
    assert!(rollup_fill(&rcd, &[], &[]).unwrap().is_empty());

    let full_multi = vec![
        make_cell(&[10, 1], 0, 2, 20),
        make_cell(&[10, 2], 0, 3, 30),
    ];
    assert!(rollup_fill(&rcd, &full_multi, &[]).is_err());

    let full_filtered = vec![
        make_cell(&[20, 1], 0, 2, 20),
        make_cell(&[20, 2], 0, 4, 40),
        make_cell(&[30, 9], 0, 1, 15),
    ];
    let stored_filtered = vec![make_cell(&[20], 0, 6, 60)];
    let filled = rollup_fill(&rcd, &full_filtered, &stored_filtered).unwrap();
    assert_eq!(filled.len(), 2);
    assert_eq!(filled[0].hdr.keys[0], 20);
    assert_eq!(filled[0].hdr.row_count, 6);
    assert_eq!(filled[1].hdr.keys[0], 30);
    assert_eq!(filled[1].hdr.row_count, 1);
}
