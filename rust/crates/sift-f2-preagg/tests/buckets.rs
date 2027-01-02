//! Port of `test/unit/col/f2/preagg_buckets.c` (bucket option parser, cube
//! declaration predicate, and element-cube cell layout).

use sift_f2_preagg::decl::{is_cube_declared, parse_buckets};
use sift_f2_preagg::path::{ColDef, ColKind, ColSchema, ColStore, ColType};
use sift_f2_preagg::wire::{
    PreaggBins, PreaggCubeDesc, PreaggDistRef, PreaggGroupHdr, PreaggMeasure, SIFT_PAG_NBINS, SIFT_PCUBE_ELEMENTS,
    SIFT_PCUBE_LIST, SIFT_PCUBE_PER_FACT,
};

fn def(parent: Option<usize>, kind: ColKind, store: ColStore, scale: u8, path: &str, name: &str) -> ColDef {
    ColDef {
        name: name.to_owned(),
        path: (!path.is_empty()).then(|| path.to_owned()),
        parent,
        kind,
        store,
        col_type: ColType::Other,
        scale,
        lane: 0,
        flags: 0,
        is_map_key: false,
    }
}

fn fixture_schema() -> ColSchema {
    ColSchema {
        cols: vec![
            def(None, ColKind::Scalar, ColStore::Int, 0, "", "id"),
            def(None, ColKind::Group, ColStore::Int, 0, "metrics.*", ""),
            def(Some(1), ColKind::Scalar, ColStore::Str, 0, "metrics.*#key", ""),
            def(Some(1), ColKind::Scalar, ColStore::F8, 0, "metrics.*", ""),
            def(None, ColKind::Group, ColStore::Int, 0, "items[]", ""),
            def(Some(4), ColKind::Scalar, ColStore::Int, 0, "items[].qty", ""),
            def(Some(4), ColKind::Scalar, ColStore::Str, 0, "items[].kind", ""),
            def(None, ColKind::Scalar, ColStore::Int, 2, "", "price"),
        ],
    }
}

#[test]
fn buckets_parse_valid_and_invalid() {
    let schema = fixture_schema();
    assert_eq!(parse_buckets(b"", Some(&schema), true, 16).unwrap(), (vec![], vec![]));
    let (leaves, cuts) =
        parse_buckets(b" metrics.* : [ 6.0 , 8 ] ; items[].qty: [-2, 5];", Some(&schema), true, 16).unwrap();
    assert_eq!(leaves, vec![3, 5]);
    assert_eq!(cuts, vec![[6.0, 8.0], [-2.0, 5.0]]);
    assert_eq!(
        parse_buckets(b"\"metrics.*\": [1e-3, 2.5e2]", Some(&schema), true, 16).unwrap(),
        (vec![3], vec![[1e-3, 2.5e2]])
    );
    assert_eq!(parse_buckets(b"id: [1, 2]", Some(&schema), true, 16).unwrap(), (vec![0], vec![[1.0, 2.0]]));
    assert_eq!(parse_buckets(b"nothing.*: [1, 2]", Some(&schema), false, 16).unwrap(), (vec![], vec![]));
    assert!(parse_buckets(b"anything[].x: [1, 2]", None, true, 16).is_ok());

    for (opt, needle) in [
        ("nothing.*: [1, 2]", "is not a leaf"),
        ("items[]: [1, 2]", "is not a leaf"),
        ("items[].kind: [1, 2]", "is not a number"),
        ("price: [1, 2]", "scaled numeric"),
        ("items[].qty: [1.5, 2]", "must be integers"),
        ("metrics.*: [8, 6]", "below the second"),
        ("metrics.*: [6, 6]", "below the second"),
        ("metrics.*: [6, inf]", "finite numbers"),
        ("metrics.*: [nan, 8]", "finite numbers"),
        ("metrics.*: [6, 8", "finite numbers"),
        ("metrics.* [6, 8]", "expected :"),
        (": [6, 8]", "name is missing"),
        ("metrics.*: [6, 8] items[].qty: [1, 2]", "expected ;"),
        ("metrics.*: [6, 8]; metrics.*: [1, 2]", "named twice"),
    ] {
        let err = parse_buckets(opt.as_bytes(), Some(&schema), true, 16).unwrap_err();
        assert!(err.contains(needle), "{opt:?}: expected {needle:?} in {err:?}");
    }

    assert!(!is_cube_declared(0, 0, &[], 0, 0, 1, &[]));
    assert!(is_cube_declared(0, 0, &[], 1, 0, 1, &[]));
}

#[test]
fn element_cube_cell_layout() {
    for nm in 0..=3u8 {
        for bm in 0..=nm {
            for pf in [false, true] {
                for nd in 0..=2u8 {
                    let cd = PreaggCubeDesc {
                        nmeasures: nm,
                        bin_meas: bm,
                        ndistinct: nd,
                        flags: if pf {
                            SIFT_PCUBE_ELEMENTS | SIFT_PCUBE_LIST | SIFT_PCUBE_PER_FACT
                        } else {
                            SIFT_PCUBE_ELEMENTS
                        },
                        ..PreaggCubeDesc::default()
                    };
                    let csz = cd.cell_size();
                    assert_eq!(csz % 8, 0);
                    assert_eq!(cd.cell_ndist(), usize::from(nd) * if bm != 0 { SIFT_PAG_NBINS + 1 } else { 1 });
                    let mut end = PreaggGroupHdr::WIRE_SIZE + usize::from(nm) * PreaggMeasure::WIRE_SIZE;
                    if bm != 0 {
                        end += PreaggBins::WIRE_SIZE;
                    }
                    assert_eq!(cd.fact_offset(), end);
                    if pf {
                        let expect_fact = 8
                            + usize::from(nm) * PreaggMeasure::WIRE_SIZE
                            + if bm != 0 { PreaggBins::WIRE_SIZE } else { 0 };
                        assert_eq!(cd.fact_size(), expect_fact);
                        end += expect_fact;
                    } else {
                        assert_eq!(cd.fact_size(), 0);
                    }
                    assert_eq!(cd.refs_offset(), end);
                    if nd > 0 {
                        assert_eq!(cd.dist_offset(0), end);
                        let last = usize::from(nd - 1) * if bm != 0 { SIFT_PAG_NBINS + 1 } else { 1 }
                            + if bm != 0 { SIFT_PAG_NBINS } else { 0 };
                        assert_eq!(cd.dist_offset(last) + PreaggDistRef::WIRE_SIZE, csz);
                    } else {
                        assert_eq!(end, csz);
                    }
                }
            }
        }
    }
}
