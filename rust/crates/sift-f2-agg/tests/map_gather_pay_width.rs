use sift_abi::agg::{SVEC_BOOL, SVEC_DATUM, SVEC_DICT32, SVEC_F64, SVEC_I32, SVEC_I64};
use sift_f2_agg::map_preagg::write_scalar_lane_bytes;

const VEC_LEN: usize = 2048;

#[test]
fn scalar_lane_write_respects_exact_width_across_full_vector() {
    // SVEC_BOOL: 1 byte/lane (2048 bytes total). Writing 8 bytes/lane would OOB at idx >= 256.
    let mut bool_buf = vec![0xAAu8; VEC_LEN];
    for i in 0..VEC_LEN {
        let v = if i % 3 == 0 { 0 } else { (i as u64) | (1u64 << 40) };
        write_scalar_lane_bytes(SVEC_BOOL, &mut bool_buf, i, v);
    }
    for (i, &b) in bool_buf.iter().enumerate() {
        assert_eq!(b, u8::from(i % 3 != 0), "bool lane {i}");
    }

    // SVEC_I32 and SVEC_DICT32: 4 bytes/lane (8192 bytes total). Writing 8 bytes/lane would OOB at idx >= 1024.
    for vtype in [SVEC_I32, SVEC_DICT32] {
        let mut i32_buf = vec![0xCCu8; VEC_LEN * 4];
        for i in 0..VEC_LEN {
            let v = ((i as i32).wrapping_mul(37).wrapping_sub(1000)) as i64 as u64;
            write_scalar_lane_bytes(vtype, &mut i32_buf, i, v);
        }
        for i in 0..VEC_LEN {
            let got = i32::from_ne_bytes(i32_buf[i * 4..i * 4 + 4].try_into().unwrap());
            let exp = (i as i32).wrapping_mul(37).wrapping_sub(1000);
            assert_eq!(got, exp, "i32 lane {i} vtype={vtype}");
        }
    }

    // 8-byte scalar/datum lanes: SVEC_I64, SVEC_F64, SVEC_DATUM.
    for vtype in [SVEC_I64, SVEC_F64, SVEC_DATUM] {
        let mut wide_buf = vec![0xDDu8; VEC_LEN * 8];
        for i in 0..VEC_LEN {
            let v = 0x1122_3344_5566_7700u64 ^ (i as u64);
            write_scalar_lane_bytes(vtype, &mut wide_buf, i, v);
        }
        for i in 0..VEC_LEN {
            let got = u64::from_ne_bytes(wide_buf[i * 8..i * 8 + 8].try_into().unwrap());
            let exp = 0x1122_3344_5566_7700u64 ^ (i as u64);
            assert_eq!(got, exp, "wide lane {i} vtype={vtype}");
        }
    }
}
