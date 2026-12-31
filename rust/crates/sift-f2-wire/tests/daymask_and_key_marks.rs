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
    let fvals = [f64::NEG_INFINITY, -1.5, -0.0, 0.0, 1.5, f64::INFINITY, f64::NAN];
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
    let nums: &[&[u8]] = &[b"-Infinity", b"-100", b"-0.50", b"0.00", b"0.05", b"10", b"Infinity", b"NaN"];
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

/// Marks of one granule with two frames. The keys of frame `f` are all bytes `f`, its times `10 * f` to `10 * f + 5`.
fn two_frames(time_col: u16) -> (Vec<u8>, SiftKeySpec) {
    let mut spec = SiftKeySpec { ncols: 1, key_bytes: 8, ..Default::default() };
    spec.cols[0] = SiftKeyCol::new(SiftKeyKind::Int8, false, false);
    let kb = usize::from(spec.key_bytes);
    let head = SiftKeyMarksHdr {
        magic: SIFT_KEY_MARKS_MAGIC,
        version: SIFT_KEY_MARKS_VERSION_V2,
        nkey_cols: 1,
        key_bytes: spec.key_bytes,
        ngranules: 1,
        flags: SIFT_KEY_MARKS_HAS_HI | SIFT_KEY_MARKS_SUBGRAN,
    };
    let sub = SiftKeySubMarksHdr { total_sub: 2, frame_rows: SIFT_KEY_SUBGRAN_ROWS, time_col };
    let mut blob = vec![0; SiftKeyMarksHdr::WIRE_SIZE];
    head.encode(&mut blob).unwrap();
    blob.extend([vec![0; kb], vec![1; kb]].concat());
    let at = blob.len();
    blob.resize(at + SiftKeySubMarksHdr::WIRE_SIZE, 0);
    sub.encode(&mut blob[at..]).unwrap();
    blob.extend([0u32, 2].iter().flat_map(|offset| offset.to_le_bytes()));
    for frame in 0..2u8 {
        blob.extend(vec![frame; 2 * kb]);
        if time_col > 0 {
            blob.extend([0i64, 5].iter().flat_map(|time| (i64::from(frame) * 10 + time).to_le_bytes()));
        }
    }
    (blob, spec)
}

#[test]
fn a_frame_gives_its_own_keys_and_times() {
    for (time_col, times) in [(3, [Some((0, 5)), Some((10, 15))]), (0, [None, None])] {
        let (blob, spec) = two_frames(time_col);
        let marks = KeyMarks::verify(&blob, &spec, 1).unwrap();
        assert_eq!(marks.sub_count(0), 2);
        for frame in 0..2 {
            assert!(marks.sub_lo(0, frame).iter().chain(marks.sub_hi(0, frame)).all(|&byte| u32::from(byte) == frame));
            assert_eq!(marks.sub_time_bounds(0, frame), times[frame as usize]);
        }
    }
}
