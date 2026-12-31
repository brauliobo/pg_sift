use core::ptr;
use sift_abi::agg::{SVEC_BOOL, SVEC_F64, SVEC_I32, SVEC_I64};
use sift_pg_col::host::types::agg::{CSiftVec, CSiftVecMeta};

#[test]
fn empty_vec_returns_empty_typed_slices_and_no_bitmaps() {
    let v = CSiftVec::empty_typed(SVEC_I64);
    assert!(v.is_empty());
    assert_eq!(v.len(), 0);
    assert_eq!(v.ty(), SVEC_I64);
    assert_eq!(v.i64s(), Some(&[][..]));
    assert_eq!(v.f64s(), None);
    assert_eq!(v.valid_words(), None);
    assert_eq!(v.nan_words(), None);
    assert_eq!(v.sel_slice(), None);
    assert!(v.is_valid(0));
    assert!(!v.is_nan(0));
    assert_eq!(v.int_value_at(0), None);
}

#[test]
fn typed_readers_check_tag_and_bounds() {
    let mut vals = [10i64, -20, 30];
    let mut valid = [0b101u64];
    let nan = [0b010u64];
    let mut sel = [0u16, 2, 1];
    // SAFETY: all backing arrays outlive `v` and cover `len = 3`.
    let mut v = unsafe {
        CSiftVec::from_parts(
            SVEC_I64,
            3,
            vals.as_mut_ptr().cast(),
            valid.as_mut_ptr(),
            sel.as_mut_ptr(),
            nan.as_ptr(),
            ptr::null(),
            CSiftVecMeta { dense: true, ..Default::default() },
        )
    };
    assert_eq!(v.i64s(), Some(&[10, -20, 30][..]));
    assert_eq!(v.i32s(), None);
    assert_eq!(v.f64s(), None);
    assert_eq!(v.int_value_at(0), Some(10));
    assert_eq!(v.int_value_at(2), Some(30));
    assert_eq!(v.int_value_at(3), None);
    assert!(v.is_valid(0));
    assert!(!v.is_valid(1));
    assert!(v.is_valid(2));
    assert!(!v.is_nan(0));
    assert!(v.is_nan(1));
    assert_eq!(v.sel_slice(), Some(&[0u16, 2, 1][..]));

    v.truncate(2);
    assert_eq!(v.len(), 2);
    assert_eq!(v.i64s(), Some(&[10, -20][..]));
    v.clear_sel();
    v.clear_nan();
    v.clear_valid();
    assert_eq!(v.sel_slice(), None);
    assert_eq!(v.nan_words(), None);
    assert!(v.is_valid(1));
}

#[test]
fn i32_bool_and_f64_readers() {
    let mut b = [1u8, 0u8];
    // SAFETY: `b` outlives `vb` and covers 2 `u8` lanes.
    let vb = unsafe {
        CSiftVec::from_parts(
            SVEC_BOOL,
            2,
            b.as_mut_ptr(),
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null(),
            ptr::null(),
            CSiftVecMeta { all_valid: true, dense: true, ..Default::default() },
        )
    };
    assert_eq!(vb.bools(), Some(&[1u8, 0][..]));
    assert_eq!(vb.int_value_at(0), Some(1));
    assert_eq!(vb.int_value_at(1), Some(0));

    let mut i32s = [-5i32, 42];
    // SAFETY: `i32s` outlives `vi` and covers 2 `i32` lanes.
    let vi = unsafe {
        CSiftVec::from_parts(
            SVEC_I32,
            2,
            i32s.as_mut_ptr().cast(),
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null(),
            ptr::null(),
            CSiftVecMeta { all_valid: true, dense: true, ..Default::default() },
        )
    };
    assert_eq!(vi.i32s(), Some(&[-5i32, 42][..]));
    assert_eq!(vi.int_value_at(0), Some(-5));

    let mut f64s = [1.5f64, -2.25];
    // SAFETY: `f64s` outlives `vf` and covers 2 `f64` lanes.
    let vf = unsafe {
        CSiftVec::from_parts(
            SVEC_F64,
            2,
            f64s.as_mut_ptr().cast(),
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null(),
            ptr::null(),
            CSiftVecMeta { all_valid: true, dense: true, ..Default::default() },
        )
    };
    assert_eq!(vf.f64s(), Some(&[1.5, -2.25][..]));
    assert_eq!(vf.int_value_at(0), None);
}
