use sift_host::{SiftError, SiftErrorKind};
use sift_pg_base::{
    BorrowedView, opt_mut, opt_ref, require_mut, require_ref, slice_i32, slice_i32_mut,
};

#[test]
fn opt_ref_and_opt_mut_handle_null_and_non_null() {
    let mut val = 42u64;
    let mut buf = [0u64; 2];
    // SAFETY: 1-byte offset inside `buf` is misaligned for `u64`.
    let mis_const = unsafe { buf.as_ptr().cast::<u8>().add(1).cast::<u64>() };
    let mis_mut = unsafe { buf.as_mut_ptr().cast::<u8>().add(1).cast::<u64>() };
    // SAFETY: null, misaligned, and live stack pointers are all valid inputs.
    unsafe {
        assert!(opt_ref::<u64>(core::ptr::null()).is_none());
        assert!(opt_mut::<u64>(core::ptr::null_mut()).is_none());
        assert!(opt_ref(mis_const).is_none());
        assert!(opt_mut(mis_mut).is_none());
        assert_eq!(opt_ref(&raw const val), Some(&42));
        if let Some(r) = opt_mut(&raw mut val) {
            *r = 99;
        }
    }
    assert_eq!(val, 99);
}

#[test]
fn slice_i32_clamps_non_positive_and_null() {
    let data = [10u32, 20, 30];
    // SAFETY: non-positive lengths never dereference `p`; positive length matches `data`.
    unsafe {
        assert_eq!(slice_i32(data.as_ptr(), -1), &[]);
        assert_eq!(slice_i32(data.as_ptr(), i32::MIN), &[]);
        assert_eq!(slice_i32(data.as_ptr(), 0), &[]);
        assert_eq!(slice_i32::<u32>(core::ptr::null(), 3), &[]);
        assert_eq!(slice_i32::<u32>(core::ptr::null(), -5), &[]);
        assert_eq!(slice_i32(data.as_ptr(), 2), &[10, 20]);
        assert_eq!(slice_i32(data.as_ptr(), 3), &[10, 20, 30]);
    }
}

#[test]
fn slice_i32_mut_clamps_non_positive_and_mutates_valid() {
    let mut data = [1i32, 2, 3, 4];
    // SAFETY: non-positive lengths never dereference `p`; positive length matches `data`.
    unsafe {
        assert_eq!(slice_i32_mut(data.as_mut_ptr(), -1), &mut []);
        assert_eq!(slice_i32_mut(data.as_mut_ptr(), i32::MIN), &mut []);
        assert_eq!(slice_i32_mut(data.as_mut_ptr(), 0), &mut []);
        assert_eq!(slice_i32_mut::<i32>(core::ptr::null_mut(), 4), &mut []);
        let s = slice_i32_mut(data.as_mut_ptr(), 3);
        for x in s.iter_mut() {
            *x *= 10;
        }
    }
    assert_eq!(data, [10, 20, 30, 4]);
}

#[test]
fn require_ref_and_mut_return_invalid_param_on_null() {
    let mut val = 7i64;
    // SAFETY: null pointer and live stack pointer are both valid inputs.
    unsafe {
        let err = require_ref::<i64>(core::ptr::null(), "header").unwrap_err();
        assert!(matches!(
            err.kind(),
            SiftErrorKind::InvalidParam { msg } if msg.contains("header")
        ));
        let err_mut = require_mut::<i64>(core::ptr::null_mut(), "state").unwrap_err();
        assert!(matches!(
            err_mut.kind(),
            SiftErrorKind::InvalidParam { msg } if msg.contains("state")
        ));
        assert_eq!(require_ref(&raw const val, "val").ok(), Some(&7));
        if let Ok(r) = require_mut(&raw mut val, "val") {
            *r = 123;
        }
    }
    assert_eq!(val, 123);
}

#[test]
fn borrowed_view_trait_parses_raw_c_struct_once() {
    #[repr(C)]
    struct RawReq {
        items: *const u32,
        nitems: i32,
    }

    struct ReqView<'a> {
        items: &'a [u32],
    }

    impl<'a> BorrowedView<'a, RawReq> for ReqView<'a> {
        unsafe fn from_raw(raw: *const RawReq) -> Result<Self, SiftError> {
            // SAFETY: caller guarantees `raw` and `raw.items` are valid for `'a`.
            let r = unsafe { require_ref(raw, "RawReq") }?;
            // SAFETY: `slice_i32` clamps non-positive lengths and null pointers.
            let items = unsafe { slice_i32(r.items, r.nitems) };
            Ok(Self { items })
        }
    }

    let elems = [5u32, 6, 7];
    let raw = RawReq {
        items: elems.as_ptr(),
        nitems: 3,
    };
    let raw_neg = RawReq {
        items: elems.as_ptr(),
        nitems: -4,
    };
    // SAFETY: stack structs and backing slice are live for this test.
    unsafe {
        assert!(ReqView::from_raw(core::ptr::null()).is_err());
        let view = ReqView::from_raw(&raw const raw).expect("valid RawReq");
        assert_eq!(view.items, &[5, 6, 7]);
        let neg = ReqView::from_raw(&raw const raw_neg).expect("negative len clamps");
        assert_eq!(neg.items, &[]);
    }
}
