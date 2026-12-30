use sift_col_am::gorder_seek::{
    GordGrpSpan, SIFT_CGORD_GRP_PACK_MIN, SIFT_CGORD_GRP_PACKED, SIFT_CGORD_POS, SIFT_CGORD_SEEK,
    addr_codes_slice, encode_grp_pack_spans, encode_pos_chunk, encode_seek_chunk,
};

#[test]
fn addr_codes_slice_compacts_offset_bits() {
    let av = [(10i64 << 9) | 1, (11i64 << 9) | 3, (12i64 << 9) | 2];
    let mut dv = [0i64; 3];
    let ob = addr_codes_slice(&av, &mut dv);
    assert_eq!(ob, 2);
    assert_eq!(dv, [(10 << 2) | 1, (11 << 2) | 3, (12 << 2) | 2]);
}

#[test]
fn encode_seek_and_pos_chunks_align_and_set_flags() {
    let kv: Vec<i64> = (0..96).map(|i| 1000 + i * 10).collect();
    let av: Vec<i64> = (0..96).map(|i| ((i / 4) << 9) | (i % 4)).collect();

    let mut buf = Vec::new();
    let (enc, ok) = encode_seek_chunk(&mut buf, &kv, &av);
    assert!(ok);
    assert_eq!(enc.pad & 0xFF, SIFT_CGORD_SEEK);
    assert!(enc.klen > 0);
    assert!(enc.alen > 0);
    assert_eq!(buf.len() % 8, 0);

    let mut pos_buf = Vec::new();
    let pv: Vec<i64> = (0..64).map(|i| 500 + i * 2).collect();
    let pos_enc = encode_pos_chunk(&mut pos_buf, &pv);
    assert_eq!(pos_enc.pad, SIFT_CGORD_POS | (1u32 << 8));
    assert_eq!(pos_enc.alen, 8);
    assert!(pos_enc.klen > 0);
    assert_eq!(pos_buf.len() % 8, 0);
}

#[test]
fn encode_grp_pack_spans_respects_threshold_and_encodes() {
    let small: Vec<GordGrpSpan> = (0..10)
        .map(|i| GordGrpSpan {
            group: i,
            vstart: (i as u32) * 2,
            vcount: 2,
            ncount: 0,
        })
        .collect();
    let mut out = Vec::new();
    assert_eq!(encode_grp_pack_spans(&mut out, &small, 20), 0);
    assert!(out.is_empty());

    let n = SIFT_CGORD_GRP_PACK_MIN as usize;
    let spans: Vec<GordGrpSpan> = (0..n)
        .map(|i| GordGrpSpan {
            group: 100 + i as i64,
            vstart: (i as u32) * 3,
            vcount: 3,
            ncount: 0,
        })
        .collect();
    let flags = encode_grp_pack_spans(&mut out, &spans, (n as u32) * 3);
    assert_ne!(flags & SIFT_CGORD_GRP_PACKED, 0);
    assert!(!out.is_empty());
    assert_eq!(out.len() % 8, 0);
    assert_eq!(i64::from_le_bytes(out[0..8].try_into().unwrap()), 100);
}
