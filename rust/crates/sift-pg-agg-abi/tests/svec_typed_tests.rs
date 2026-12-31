use sift_pg_agg_abi::svec_typed::{SvecMut, SvecSlice, VecView, width};
use sift_pg_agg_abi::vector::*;

#[repr(align(16))]
struct Buffer([u8; 80]);

#[test]
fn scalar_lanes_end_at_canary() {
    for (tag, size, bits, expected) in [
        (SVEC_BOOL, 1, 256, 1),
        (SVEC_I32, 4, u64::MAX, -1),
        (SVEC_DICT32, 4, u64::MAX, i64::from(u32::MAX)),
        (SVEC_I64, 8, u64::MAX, -1),
        (SVEC_F64, 8, (-1.25f64).to_bits(), (-1.25f64).to_bits() as i64),
        (SVEC_NUM64, 8, 123, 123),
        (SVEC_DATUM, 8, 0x123456789, 0x123456789),
    ] {
        assert_eq!(width(tag), Some(size));
        let mut buf = Buffer([0xa5; 80]);
        // SAFETY: The aligned buffer contains three initialized lanes followed by a canary.
        unsafe {
            let v = CSiftVec::from_parts(CSiftVecParts {
                data: buf.0.as_mut_ptr(),
                r#type: tag,
                len: 3,
                ..Default::default()
            })
            .unwrap();
            let mut dst = SvecMut::from_raw(tag, v.data_mut_ptr(), 3).unwrap();
            assert_eq!(dst.write_scalar(0, 0), Ok(()));
            assert_eq!(dst.write_key(2, [bits, u64::MAX]), Ok(()));
            assert!(dst.write_scalar(3, bits).is_err());
            assert_eq!(dst.copy_lane(2, 0), Ok(()));
            assert!(dst.copy_lane(3, 0).is_err());
            assert!(dst.copy_lane(0, 3).is_err());
            assert_eq!(VecView::new(&v).read_scalar_lane(0).unwrap(), expected);
            assert_eq!(VecView::new(&v).read_scalar_lane(2).unwrap(), expected);
            assert!(VecView::new(&v).read_scalar_lane(3).is_err());
        }
        assert_eq!(&buf.0[size..2 * size], &[0xa5; 8][..size]);
        assert!(buf.0[3 * size..].iter().all(|&b| b == 0xa5));
    }
}

#[test]
fn wide_keys_preserve_both_words() {
    let words = [0x0123456789abcdefu64, 0xfedcba9876543210];
    for tag in [SVEC_STRVIEW, SVEC_UUID, SVEC_INTERVAL, SVEC_NUM128] {
        assert_eq!(width(tag), Some(16));
        let mut buf = Buffer([0; 80]);
        let data = buf.0.as_mut_ptr();
        // SAFETY: Two initialized 16-byte lanes are aligned for every tested type.
        unsafe {
            let mut dst = SvecMut::from_raw(tag, data, 2).unwrap();
            assert!(dst.write_scalar(0, 42).is_err());
            assert_eq!(dst.write_key(1, words), Ok(()));
            assert!(dst.write_key(2, words).is_err());
            let src = SvecSlice::from_raw(tag, data, 2).unwrap();
            assert_eq!(src.scalar(1), None);
            assert!(matches!(
                (tag, src),
                (SVEC_STRVIEW, SvecSlice::StrView(_))
                    | (SVEC_UUID, SvecSlice::Uuid(_))
                    | (SVEC_INTERVAL, SvecSlice::Interval(_))
                    | (SVEC_NUM128, SvecSlice::Num128(_))
            ));
        }
        assert_eq!(&buf.0[..16], &[0; 16]);
        assert_eq!(&buf.0[16..24], &words[0].to_ne_bytes());
        assert_eq!(&buf.0[24..32], &words[1].to_ne_bytes());
        assert_eq!(&buf.0[32..], &[0; 48]);
    }
}

#[test]
fn num256_requires_four_words() {
    assert_eq!(width(SVEC_NUM256), Some(32));
    let mut buf = Buffer([0; 80]);
    let data = buf.0.as_mut_ptr();
    // SAFETY: The buffer holds two initialized, aligned 32-byte lanes.
    unsafe {
        let mut dst = SvecMut::from_raw(SVEC_NUM256, data, 2).unwrap();
        assert!(dst.write_key(1, [1, 2]).is_err());
        if let SvecMut::Num256(xs) = dst {
            xs[1].write([1, 2, 3, 4]);
        }
        assert!(matches!(
            SvecSlice::from_raw(SVEC_NUM256, data, 2),
            Some(SvecSlice::Num256([[0, 0, 0, 0], [1, 2, 3, 4]]))
        ));
    }
    assert_eq!(&buf.0[64..], &[0; 16]);
}

#[test]
fn reject_invalid_layouts_before_borrowing() {
    let mut buf = Buffer([0; 80]);
    let p = buf.0.as_mut_ptr();
    for (tag, data, len) in [
        (u32::MAX, p, 1),
        (SVEC_BOOL, core::ptr::null_mut(), 1),
        (SVEC_I32, p.wrapping_add(1), 1),
        (SVEC_DICT32, p.wrapping_add(2), 1),
        (SVEC_I64, p.wrapping_add(4), 1),
        (SVEC_STRVIEW, p.wrapping_add(8), 1),
        (SVEC_NUM256, p, usize::MAX),
    ] {
        // SAFETY: These invalid layouts must be rejected before constructing a slice.
        unsafe {
            assert!(SvecSlice::from_raw(tag, data, len).is_none());
            assert!(SvecMut::from_raw(tag, data, len).is_err());
        }
    }
}

#[test]
fn puts_report_every_rejected_value() {
    let mut buf = Buffer([0xa5; 80]);
    let p = buf.0.as_mut_ptr();
    // SAFETY: the aligned buffer holds two lanes of every bound type.
    unsafe {
        let mut ints = SvecMut::from_raw(SVEC_I32, p, 2).unwrap();
        assert!(ints.write_scalar(2, 1).is_err());
        assert!(ints.write_key(2, [1, 0]).is_err());
        assert!(ints.copy_lane(2, 0).is_err());
        assert!(ints.copy_lane(0, 2).is_err());
        for tag in [SVEC_STRVIEW, SVEC_UUID, SVEC_INTERVAL, SVEC_NUM128, SVEC_NUM256] {
            assert!(SvecMut::from_raw(tag, p, 2).unwrap().write_scalar(0, 1).is_err());
        }
        assert!(SvecMut::from_raw(SVEC_NUM256, p, 2).unwrap().write_key(0, [1, 2]).is_err());
    }
    assert_eq!(buf.0, [0xa5; 80]);
}
