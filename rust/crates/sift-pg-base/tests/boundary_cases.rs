use sift_pg_base::{
    cstr::{cstring_lossy, write_cstr_buf},
    guard::{SiftStatus, host_out},
    pg::mem::checked_array_bytes,
    view::slice_i32,
};

#[test]
fn bounded_c_strings_reserve_the_terminator() {
    let src = cstring_lossy(b"a\0b");
    assert_eq!(src.as_bytes(), b"a b");
    for (cap, expected) in [
        (0, &b""[..]),
        (1, b"\0"),
        (2, b"a\0"),
        (3, b"a \0"),
        (4, b"a b\0"),
        (5, b"a b\0"),
    ] {
        let mut dst = [0xff; 6];
        let n = write_cstr_buf(&mut dst[..cap], src.as_bytes());
        assert_eq!(n, expected.len().saturating_sub(1));
        assert_eq!(&dst[..expected.len()], expected);
        assert_eq!(dst[cap], 0xff);
    }
}

#[test]
fn signed_views_preserve_only_the_requested_prefix() {
    let data = [1, 2];
    for (count, len) in [(i32::MIN, 0), (-1, 0), (0, 0), (1, 1), (2, 2)] {
        // SAFETY: Every positive count fits the live array.
        let view = unsafe { slice_i32(data.as_ptr(), count) };
        assert_eq!(view, &data[..len]);
    }
}

#[test]
fn typed_allocations_respect_the_last_addressable_element() {
    let max = isize::MAX as usize / 8;
    for count in [0, 1, max] {
        assert_eq!(checked_array_bytes::<u64>(count).unwrap(), count * 8);
    }
    for count in [max + 1, usize::MAX] {
        assert!(checked_array_bytes::<u64>(count).is_err());
    }
}

#[test]
fn failed_host_outputs_retain_full_width_error_arguments() {
    for requested in [0, 1, u32::MAX] {
        let err = host_out(0, |out, eb| {
            *out = 42;
            eb.set_args(requested, 0);
            SiftStatus::ErrArenaFull
        })
        .unwrap_err();
        assert_eq!(
            err.kind(),
            sift_host::SiftError::arena_full(requested, 0).kind()
        );
    }
}
