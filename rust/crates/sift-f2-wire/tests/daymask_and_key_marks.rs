use sift_f2_wire::key_marks::*;

#[test]
fn key_encoding_preserves_order_across_types() {
    // Int8 ASC & DESC + NULLS_FIRST/LAST
    let col_asc = SiftKeyCol::new(SiftKeyKind::Int8, false, false);
    let col_desc = SiftKeyCol::new(SiftKeyKind::Int8, true, true);
    let mut a = [0u8; 16];
    let mut b = [0u8; 16];
    let mut c = [0u8; 16];
    encode_key_val(&col_asc, SiftKeyVal::Int(-10), &mut a).unwrap();
    encode_key_val(&col_asc, SiftKeyVal::Int(0), &mut b).unwrap();
    encode_key_val(&col_asc, SiftKeyVal::Null, &mut c).unwrap();
    assert!(a < b && b < c);

    encode_key_val(&col_desc, SiftKeyVal::Null, &mut a).unwrap();
    encode_key_val(&col_desc, SiftKeyVal::Int(100), &mut b).unwrap();
    encode_key_val(&col_desc, SiftKeyVal::Int(-5), &mut c).unwrap();
    assert!(a < b && b < c);

    // Float8: -inf < -1.0 < -0.0 == +0.0 < 1.0 < +inf < NaN
    let col_f8 = SiftKeyCol::new(SiftKeyKind::Float8, false, false);
    let fvals = [
        f64::NEG_INFINITY,
        -1.5,
        -0.0,
        0.0,
        1.5,
        f64::INFINITY,
        f64::NAN,
    ];
    let encs: Vec<[u8; 9]> = fvals
        .iter()
        .map(|&v| {
            let mut out = [0u8; 9];
            encode_key_val(&col_f8, SiftKeyVal::Float(v), &mut out).unwrap();
            out
        })
        .collect();
    assert!(encs[0] < encs[1]);
    assert!(encs[1] < encs[2]);
    assert_eq!(encs[2], encs[3]); // -0.0 == +0.0
    assert!(encs[3] < encs[4]);
    assert!(encs[4] < encs[5]);
    assert!(encs[5] < encs[6]); // NaN greatest

    // Numeric: -Infinity < -100 < -0.5 < 0 < 0.05 < 10 < Infinity < NaN
    let col_num = SiftKeyCol::new(SiftKeyKind::Numeric, false, false);
    let nums: &[&[u8]] = &[
        b"-Infinity",
        b"-100",
        b"-0.50",
        b"0.00",
        b"0.05",
        b"10",
        b"Infinity",
        b"NaN",
    ];
    let nencs: Vec<Vec<u8>> = nums
        .iter()
        .map(|&s| {
            let mut out = vec![0u8; 32];
            let (n, trunc) = encode_key_val(&col_num, SiftKeyVal::Bytes(s), &mut out).unwrap();
            assert!(!trunc);
            out.truncate(n);
            out
        })
        .collect();
    for pair in nencs.windows(2) {
        assert!(pair[0] < pair[1]);
    }
}

#[test]
fn sub_frame_mask_filters_keys_and_time_windows() {
    use sift_f2_wire::key_marks::*;

    let mut spec = SiftKeySpec {
        ncols: 1,
        key_bytes: 16,
        cols: [SiftKeyCol::default(); SIFT_KEY_COLS_MAX],
    };
    spec.cols[0] = SiftKeyCol::new(SiftKeyKind::Int8, false, false);

    let enc = |v: i64| -> [u8; 16] {
        let mut b = [0u8; 16];
        let _ = encode_key_tuple(&spec, &[SiftKeyVal::Int(v)], &mut b);
        b
    };
    let frames: [(i64, i64, i64, i64); 4] = [
        (1, 10, 100, 150),
        (10, 20, 200, 250),
        (20, 30, i64::MAX, i64::MIN),
        (30, 40, 500, 550),
    ];
    let base_len = key_marks_base_size(1, 16, true) as usize;
    let off_len = key_marks_sub_off_bytes(1) as usize;
    let stride = key_marks_sub_stride(16, 2) as usize;
    let total = base_len + SiftKeySubMarksHdr::WIRE_SIZE + off_len + frames.len() * stride;
    let mut blob = vec![0u8; total];
    SiftKeyMarksHdr {
        magic: SIFT_KEY_MARKS_MAGIC,
        version: SIFT_KEY_MARKS_VERSION_V2,
        nkey_cols: 1,
        key_bytes: 16,
        ngranules: 1,
        flags: SIFT_KEY_MARKS_HAS_HI | SIFT_KEY_MARKS_EXACT | SIFT_KEY_MARKS_SUBGRAN,
    }
    .encode(&mut blob)
    .unwrap();
    blob[16..32].copy_from_slice(&enc(1));
    blob[32..48].copy_from_slice(&enc(40));
    SiftKeySubMarksHdr {
        total_sub: 4,
        frame_rows: SIFT_KEY_SUBGRAN_ROWS,
        time_col: 2,
    }
    .encode(&mut blob[base_len..])
    .unwrap();
    let off_at = base_len + SiftKeySubMarksHdr::WIRE_SIZE;
    blob[off_at..off_at + 4].copy_from_slice(&0u32.to_le_bytes());
    blob[off_at + 4..off_at + 8].copy_from_slice(&4u32.to_le_bytes());
    let sub_at = off_at + off_len;
    for (i, &(k0, k1, t0, t1)) in frames.iter().enumerate() {
        let s = sub_at + i * stride;
        blob[s..s + 16].copy_from_slice(&enc(k0));
        blob[s + 16..s + 32].copy_from_slice(&enc(k1));
        blob[s + 32..s + 40].copy_from_slice(&t0.to_le_bytes());
        blob[s + 40..s + 48].copy_from_slice(&t1.to_le_bytes());
    }

    let km = KeyMarks::verify(&blob, &spec, 1).unwrap();
    assert_eq!(km.sub_time_bounds(0, 0), Some((100, 150)));
    assert_eq!(km.sub_time_bounds(0, 2), Some((i64::MAX, i64::MIN)));

    let mut fmask = [0u64; 4];
    let wins = [(140, 160), (520, 560)];
    let (nf, live) = km
        .sub_frame_mask(0, Some(&wins), |_, _| true, &mut fmask)
        .unwrap();
    assert_eq!((nf, live), (4, 2));
    assert_eq!(fmask[0], 0b1001);

    let k25 = enc(25);
    let (nf, live) = km
        .sub_frame_mask(0, Some(&wins), |lo, _| lo <= &k25[..], &mut fmask)
        .unwrap();
    assert_eq!((nf, live), (4, 1));
    assert_eq!(fmask[0], 0b0001);
}
