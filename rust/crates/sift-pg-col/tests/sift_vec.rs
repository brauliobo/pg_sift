use core::ptr;
use sift_abi::agg::{SVEC_DICT32, SVEC_I32, SVEC_I64};
use sift_pg_col::host::types::agg::{CSiftVec, CSiftVecParts};

#[test]
fn empty_vec_returns_empty_typed_slices_and_no_valid_bitmap() {
    let v = CSiftVec::empty_typed(SVEC_I64);
    assert_eq!(v.len(), 0);
    assert_eq!(v.ty(), SVEC_I64);
    assert_eq!(v.i64s(), Some(&[][..]));
    assert_eq!(v.i32s(), None);
    assert_eq!(v.u32s(), None);
    assert_eq!(v.valid_words(), None);
}

#[test]
fn typed_readers_check_tag_and_bounds_across_mutators() {
    let mut vals = [10i64, -20, 30];
    let mut valid = [0b101u64];
    let nan = [0b010u64];
    let mut sel = [0u16, 2, 1];
    // SAFETY: all backing arrays outlive `v` and cover `len = 3`.
    let mut v = unsafe {
        CSiftVec::from_parts(CSiftVecParts {
            r#type: SVEC_I64,
            len: 3,
            data: vals.as_mut_ptr().cast(),
            valid: valid.as_mut_ptr(),
            sel: sel.as_mut_ptr(),
            nan: nan.as_ptr(),
            dense: true,
            ..Default::default()
        })
        .unwrap()
    };
    assert_eq!(v.i64s(), Some(&[10, -20, 30][..]));
    assert_eq!(v.i32s(), None);
    assert_eq!(v.valid_words(), Some(&[0b101u64][..]));

    // Truncating above the current length never grows past what `from_parts` was given.
    v.truncate(10);
    assert_eq!(v.len(), 3);
    assert_eq!(v.i64s(), Some(&[10, -20, 30][..]));
    v.truncate(2);
    assert_eq!(v.len(), 2);
    assert_eq!(v.i64s(), Some(&[10, -20][..]));
    v.clear_sel();
    v.clear_nan();
    v.clear_valid();
    v.clear_dict();
    assert!(v.nan_ptr().is_null());
    assert!(v.dict_ptr().is_null());
    assert_eq!(v.valid_words(), None);

    // Validity-only vector (`data == null`, `valid != null`) returns `None` from data readers.
    // SAFETY: `valid` covers 1 word for `len = 2`.
    let valid_only = unsafe {
        CSiftVec::from_parts(CSiftVecParts {
            r#type: SVEC_I64,
            len: 2,
            valid: valid.as_mut_ptr(),
            dense: true,
            ..Default::default()
        })
        .unwrap()
    };
    assert_eq!(valid_only.i64s(), None);
    assert_eq!(valid_only.valid_words(), Some(&[0b101u64][..]));
}

#[test]
fn constructor_refuses_c_vec_with_wrong_length_or_alignment() {
    let mut words = [0u64; 2];
    let base = words.as_mut_ptr().cast::<u8>();
    let base_parts =
        CSiftVecParts { r#type: SVEC_I64, len: 1, data: base, all_valid: true, dense: true, ..Default::default() };

    // A non-zero length read from C with no data or valid buffer is refused by `from_parts`, not a reader.
    assert!(unsafe { CSiftVec::from_parts(CSiftVecParts { len: 4, data: ptr::null_mut(), ..base_parts }) }.is_err());
    // Misaligned data, bitmap, selection pointers, or an unknown type tag with non-zero length are refused.
    assert!(unsafe { CSiftVec::from_parts(CSiftVecParts { data: base.wrapping_add(1), ..base_parts }) }.is_err());
    assert!(
        unsafe { CSiftVec::from_parts(CSiftVecParts { valid: base.wrapping_add(1).cast(), ..base_parts }) }.is_err()
    );
    assert!(unsafe { CSiftVec::from_parts(CSiftVecParts { nan: base.wrapping_add(1).cast(), ..base_parts }) }.is_err());
    assert!(unsafe { CSiftVec::from_parts(CSiftVecParts { sel: base.wrapping_add(1).cast(), ..base_parts }) }.is_err());
    assert!(unsafe { CSiftVec::from_parts(CSiftVecParts { r#type: u32::MAX, ..base_parts }) }.is_err());
}

#[test]
fn i32_and_dict32_readers() {
    let mut i32s = [-5i32, 42];
    // SAFETY: `i32s` outlives `vi` and covers 2 `i32` lanes.
    let vi = unsafe {
        CSiftVec::from_parts(CSiftVecParts {
            r#type: SVEC_I32,
            len: 2,
            data: i32s.as_mut_ptr().cast(),
            all_valid: true,
            dense: true,
            ..Default::default()
        })
        .unwrap()
    };
    assert_eq!(vi.i32s(), Some(&[-5i32, 42][..]));
    assert_eq!(vi.u32s(), None);

    let mut codes = [7u32, 9];
    // SAFETY: `codes` outlives `vc` and covers 2 `u32` lanes.
    let vc = unsafe {
        CSiftVec::from_parts(CSiftVecParts {
            r#type: SVEC_DICT32,
            len: 2,
            data: codes.as_mut_ptr().cast(),
            all_valid: true,
            dense: true,
            ..Default::default()
        })
        .unwrap()
    };
    assert_eq!(vc.u32s(), Some(&[7u32, 9][..]));
    assert_eq!(vc.i32s(), None);
}
