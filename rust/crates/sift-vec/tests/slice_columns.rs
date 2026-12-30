use sift_vec::{
    ColBuf, ColCells, ColData, ColVec, DictId, DictView, NanMask, PgTypeMeta, STRVIEW_INLINE_MAX, StrView, VEC_LEN,
    Validity, VecTag,
};

fn text(column: &ColVec<'_>) -> Vec<Option<Vec<u8>>> {
    (0..column.len()).map(|row| column.text_at(row, &mut [0; STRVIEW_INLINE_MAX]).map(<[u8]>::to_vec)).collect()
}

#[test]
fn a_column_borrows_the_storage_it_points_into() {
    let granule = (0..8192).collect::<Vec<i64>>();
    let column = ColVec::new(ColData::I64(&granule[2048..]), Validity::AllValid, 100).unwrap();
    let ColData::I64(vals) = column.data() else { panic!("wrong type") };
    assert_eq!(vals.as_ptr(), granule[2048..].as_ptr());
    assert_eq!(vals.len(), 100);
}

#[test]
fn a_buffer_shorter_than_the_slice_is_refused() {
    let vals = [0i64; 65];
    let num = |nan| ColData::Num64 { vals: &vals, scale: 2, nan };
    assert!(ColVec::new(ColData::I64(&vals), Validity::AllValid, 66).is_err());
    assert!(ColVec::new(ColData::I64(&vals), Validity::Bitmap(&[u64::MAX]), 65).is_err());
    assert!(ColVec::new(num(NanMask::Bitmap(&[0])), Validity::AllValid, 65).is_err());
    assert!(ColVec::new(num(NanMask::Bitmap(&[0, 0])), Validity::Bitmap(&[0, 0]), 65).is_ok());
    assert!(ColVec::new(ColData::I32(&vec![0; VEC_LEN + 1]), Validity::AllValid, VEC_LEN + 1).is_err());
}

#[test]
fn every_text_form_reads_the_same() {
    let dict =
        DictView { id: DictId { part_generation: 1, column: 2 }, offsets: &[0, 1, 21], bytes: b"ba value past inline" };
    let long = &b"a value past inline"[..];
    let dict = DictView { offsets: &[0, 1, 20], ..dict };
    let views = [long, b"b", b""].map(StrView::from_bytes);
    let mut buf = ColBuf::new(VecTag::Text, 0, PgTypeMeta::default()).unwrap();
    let ColCells::Text { ends, bytes } = buf.cells() else { panic!("wrong type") };
    for row in [long, b"b", b""] {
        bytes.extend_from_slice(row);
        ends.push(bytes.len() as u32);
    }
    buf.set_null(2);
    let nulls = [0b011];
    let expected = vec![Some(long.to_vec()), Some(b"b".to_vec()), None];
    let codes = [1, 0, dict.len() as u32];
    let columns = [
        ColVec::new(ColData::Str(&views), Validity::Bitmap(&nulls), 3).unwrap(),
        ColVec::new(ColData::Dict32 { codes: &codes, dict }, Validity::Bitmap(&nulls), 3).unwrap(),
        buf.view(3).unwrap(),
    ];
    for column in &columns {
        assert_eq!(text(column), expected, "{:?}", column.tag());
    }
    assert_eq!(dict.get(dict.len() as u32), None);
}

#[test]
fn a_reused_column_keeps_no_null_nan_or_text_of_the_slice_before() {
    let mut buf = ColBuf::new(VecTag::Num64, 2, PgTypeMeta::default()).unwrap();
    buf.set_nan(3);
    let column = buf.view(8).unwrap();
    assert!(column.data().nan().is_nan(3) && column.int_at(3).is_none());
    buf.reset(4);
    let column = buf.view(8).unwrap();
    assert_eq!((column.data().nan(), column.valid(), column.data().scale()), (NanMask::None, Validity::AllValid, 4));

    let mut buf = ColBuf::new(VecTag::Text, 0, PgTypeMeta::default()).unwrap();
    let ColCells::Text { ends, bytes } = buf.cells() else { panic!("wrong type") };
    bytes.extend_from_slice(b"old");
    ends.push(3);
    buf.reset(0);
    assert!(buf.view(0).unwrap().is_empty());
    assert!(buf.view(1).is_err());
}

#[test]
fn borrowed_types_have_no_writable_column() {
    assert!(ColBuf::new(VecTag::Str, 0, PgTypeMeta::default()).is_none());
    assert!(ColBuf::new(VecTag::Dict32, 0, PgTypeMeta::default()).is_none());
}
