//! Port of `test/unit/col/f2/preagg/path.c`.

use sift_f2_preagg::path::{
    ColDef, ColKind, ColSchema, ColStore, ColType, ListLookupDecl, MeasureFn, PATH_FLAG_LOSSY, PATH_FLAG_WIDE,
    PreaggPathMeasure, PreaggPathSpec, validate_paths, validate_sketch_path,
};
use sift_f2_preagg::wire::SketchKind;

fn col(
    parent: Option<usize>,
    kind: ColKind,
    path: &str,
    name: &str,
    col_type: ColType,
    store: ColStore,
    flags: u32,
) -> ColDef {
    ColDef {
        name: name.to_owned(),
        path: (!path.is_empty()).then(|| path.to_owned()),
        parent,
        kind,
        store,
        col_type,
        scale: 0,
        lane: 0,
        flags,
        is_map_key: false,
    }
}

fn fixture_schema() -> ColSchema {
    ColSchema {
        cols: vec![
            col(None, ColKind::Scalar, "", "vendor_id", ColType::Int8, ColStore::Int, 0),
            col(None, ColKind::Group, "events.items[]", "", ColType::Other, ColStore::Other, 0),
            col(Some(1), ColKind::Scalar, "events.items[].kind", "", ColType::Text, ColStore::Str, 0),
            col(Some(1), ColKind::Scalar, "events.items[].score", "", ColType::Float8, ColStore::F8, 0),
            col(Some(1), ColKind::Scalar, "events.items[].quantity", "", ColType::Int4, ColStore::Int, 0),
            col(None, ColKind::Group, "metrics.*", "", ColType::Other, ColStore::Other, 0),
            col(Some(5), ColKind::Scalar, "metrics.*#key", "", ColType::Text, ColStore::Str, 0),
            col(Some(5), ColKind::Scalar, "metrics.*", "", ColType::Float8, ColStore::F8, 0),
            col(None, ColKind::Group, "more.items[]", "", ColType::Other, ColStore::Other, 0),
            col(Some(8), ColKind::Scalar, "more.items[].status", "", ColType::Text, ColStore::Str, 0),
            col(None, ColKind::Scalar, "", "amount", ColType::Numeric, ColStore::Int, 0),
            col(None, ColKind::Scalar, "", "uuid", ColType::Uuid, ColStore::Str, 0),
            col(None, ColKind::Scalar, "", "payload", ColType::Bytea, ColStore::Str, 0),
            col(None, ColKind::Scalar, "", "lossy", ColType::Text, ColStore::Str, PATH_FLAG_LOSSY),
            col(None, ColKind::Scalar, "", "wide_amount", ColType::Numeric, ColStore::Int, PATH_FLAG_WIDE),
        ],
    }
}

fn s(v: &str) -> String {
    v.to_owned()
}

fn os(v: &str) -> Option<String> {
    Some(v.to_owned())
}

fn m(name: Option<&str>, func: MeasureFn) -> PreaggPathMeasure {
    PreaggPathMeasure { name: name.map(str::to_owned), func, fact: false }
}

#[test]
fn preagg_paths_and_sketches_validation() {
    let base = fixture_schema();
    let lookup = ListLookupDecl {
        list_path: os("events.items[]"),
        fk: s("vendor_id"),
        raw: [os("kind"), None],
        out: [os("label"), None],
        bypass: None,
    };
    let valid = PreaggPathSpec {
        unnest: os("events.items"),
        dims: vec![s("kind"), s("events.items[].quantity")],
        measures: vec![
            m(None, MeasureFn::CountStar),
            m(Some("score"), MeasureFn::Avg),
            m(Some("kind"), MeasureFn::CountDistinct),
        ],
        bucket: os("score"),
        element_enum: None,
        cuts: [6.0, 8.0],
        per_fact: true,
        list_lookup: Some(lookup.clone()),
    };
    let paths = validate_paths(&base, &valid).unwrap();
    assert_eq!(paths.group, Some(1));
    assert_eq!(paths.dims, vec![2, 4]);
    assert_eq!(paths.measures, vec![None, Some(3), Some(2)]);
    assert_eq!(paths.bucket, Some(3));
    assert_eq!(paths.fk, Some(0));
    assert_eq!(paths.raw, [Some(2), None]);
    assert_eq!(paths.bypass, None);

    let sk_kind = validate_sketch_path(&base, paths.group, "kind", false, 200).unwrap();
    assert_eq!(sk_kind.kind, SketchKind::HllBytes as u16);
    let sk_score = validate_sketch_path(&base, paths.group, "score", true, 200).unwrap();
    assert_eq!(sk_score.leaf, 3);
    assert!(validate_sketch_path(&base, paths.group, "score", true, 0).is_err());
    assert!(validate_sketch_path(&base, paths.group, "score", false, 0).is_err());
    let sk_uuid = validate_sketch_path(&base, None, "uuid", false, 0).unwrap();
    assert_eq!(sk_uuid.kind, SketchKind::HllBytes as u16);

    let row_dims = PreaggPathSpec { dims: vec![s("amount"), s("uuid"), s("payload")], ..Default::default() };
    assert_eq!(validate_paths(&base, &row_dims).unwrap().dims, vec![10, 11, 12]);

    let map = PreaggPathSpec {
        unnest: os("metrics.*"),
        dims: vec![s("key")],
        measures: vec![m(Some("value"), MeasureFn::Sum)],
        bucket: os("value"),
        cuts: [6.0, 8.0],
        ..Default::default()
    };
    let mp = validate_paths(&base, &map).unwrap();
    assert_eq!((mp.group, mp.dims, mp.measures, mp.bucket), (Some(5), vec![6], vec![Some(7)], Some(7)));

    let invalid = [
        PreaggPathSpec { dims: vec![s("wide_amount")], ..Default::default() },
        PreaggPathSpec { dims: vec![s("lossy")], ..Default::default() },
        PreaggPathSpec { measures: vec![m(None, MeasureFn::CountStar); 17], ..Default::default() },
        PreaggPathSpec { unnest: os("events[].items"), ..Default::default() },
        PreaggPathSpec { unnest: os("events.items[].kind"), ..Default::default() },
        PreaggPathSpec { unnest: os("events.items"), dims: vec![s("more.items[].status")], ..Default::default() },
        PreaggPathSpec {
            unnest: os("events.items"),
            dims: vec![s("kind"), s("events.items[].kind")],
            ..Default::default()
        },
        PreaggPathSpec {
            unnest: os("events.items"),
            measures: vec![m(Some("kind"), MeasureFn::Sum)],
            ..Default::default()
        },
        PreaggPathSpec {
            unnest: os("events.items"),
            measures: vec![m(Some("metrics.*"), MeasureFn::Count)],
            ..Default::default()
        },
        PreaggPathSpec { unnest: os("events.items"), bucket: os("quantity"), cuts: [6.5, 8.0], ..Default::default() },
        PreaggPathSpec { unnest: os("events.items"), bucket: os("score"), cuts: [8.0, 6.0], ..Default::default() },
        PreaggPathSpec {
            unnest: os("events.items"),
            bucket: os("score"),
            cuts: [6.0, f64::INFINITY],
            ..Default::default()
        },
        PreaggPathSpec { unnest: os("events.items"), bucket: os("kind"), cuts: [6.0, 8.0], ..Default::default() },
        PreaggPathSpec { per_fact: true, ..Default::default() },
        PreaggPathSpec { unnest: os("more.items"), list_lookup: Some(lookup), ..Default::default() },
        PreaggPathSpec {
            unnest: os("events.items"),
            list_lookup: Some(ListLookupDecl { fk: s("kind"), raw: [os("kind"), None], ..Default::default() }),
            ..Default::default()
        },
        PreaggPathSpec {
            unnest: os("events.items"),
            list_lookup: Some(ListLookupDecl { fk: s("vendor_id"), raw: [os("score"), None], ..Default::default() }),
            ..Default::default()
        },
        PreaggPathSpec {
            unnest: os("events.items"),
            list_lookup: Some(ListLookupDecl {
                fk: s("vendor_id"),
                raw: [os("more.items[].status"), None],
                ..Default::default()
            }),
            ..Default::default()
        },
    ];
    for (i, spec) in invalid.iter().enumerate() {
        assert!(validate_paths(&base, spec).is_err(), "case {i} must fail");
    }
}
