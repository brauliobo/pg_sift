use sift_abi::datum::{from_f32, from_i16, from_i32, from_int, from_len};
use sift_abi::pg::{BOOLOID, DATEOID, INT2OID, INT4OID, INT8OID};

#[test]
fn a_narrow_integer_fills_the_word_with_its_sign() {
    for v in [i16::MIN, -1, 0, 1, i16::MAX] {
        let word = i64::from(v) as usize;
        assert_eq!([from_i16(v), from_int(INT2OID, i64::from(v)), from_len(2, i64::from(v))], [word; 3]);
    }
    for v in [i32::MIN, -1, 0, 1, i32::MAX] {
        let word = i64::from(v) as usize;
        let wide = i64::from(v);
        assert_eq!([from_i32(v), from_int(INT4OID, wide), from_int(DATEOID, wide), from_len(4, wide)], [word; 4]);
    }
}

#[test]
fn a_float4_is_the_word_of_the_int4_with_its_bits() {
    for v in [-1.5f32, -0.0, 0.0, 1.5, f32::NEG_INFINITY] {
        assert_eq!(from_f32(v), from_i32(v.to_bits() as i32));
    }
    assert_eq!(from_f32(-0.0) as u64, 0xffff_ffff_8000_0000);
}

#[test]
fn other_types_keep_their_word() {
    assert_eq!([from_int(BOOLOID, 7), from_int(BOOLOID, 0)], [1, 0]);
    assert_eq!([from_int(INT8OID, i64::MIN), from_len(8, i64::MIN)], [i64::MIN as usize; 2]);
}
