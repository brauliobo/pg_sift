use core::mem::MaybeUninit;
use core::ptr::{null, null_mut};
use sift_pg_base::{cstr, guard::SiftStatus, view, zero};
use sift_pg_base::{guard, pg::mem};

#[test]
fn growth_respects_even_an_empty_capacity_limit() {
    let max = isize::MAX as usize;
    for limit in [0, 1, 7, max, usize::MAX] {
        for cur in [0, 1, 4, max, usize::MAX] {
            for min in [0, 1, 7, max, usize::MAX] {
                let cap = mem::checked_grow_cap(cur, min, limit);
                let bound = limit.min(max);
                assert_eq!(
                    cap.ok().map(|n| (min..=bound).contains(&n)),
                    (min <= bound).then_some(true)
                );
            }
        }
    }
}

#[test]
fn output_initializes_storage_without_dropping_it_first() {
    let mut slot = MaybeUninit::uninit();
    // SAFETY: the slot is writable, and write_opt initializes it exactly once.
    unsafe {
        guard::write_opt(slot.as_mut_ptr(), Box::new(17));
        assert_eq!(*slot.assume_init(), 17);
        guard::write_opt(null_mut(), Box::new(18));
    }
}

#[test]
fn overlapping_copies_move_in_both_directions() {
    for (from, to, expected) in [(0, 1, [1, 1, 2, 3]), (1, 0, [2, 3, 4, 4])] {
        let mut data = [1, 2, 3, 4];
        let p = data.as_mut_ptr();
        // SAFETY: both ranges fit the same live allocation.
        unsafe { guard::copy_opt(p.add(from), p.add(to), 3) };
        assert_eq!(data, expected);
    }
}

#[test]
fn pointer_outputs_write_the_slot_and_preserve_pointee_access() -> Result<(), sift_host::SiftError>
{
    let mut value = 3;
    let raw = &raw mut value;
    let host = guard::host_out(null_mut::<i32>(), |out, _| {
        // SAFETY: out is the pointer slot, not its initially null pointee.
        unsafe { guard::write_opt(out, raw) };
        SiftStatus::Ok
    })?;
    let result = guard::result_out(null_mut(), |out| {
        *out = host;
        Ok(())
    })?;
    assert_eq!(raw, result);
    // SAFETY: the pointer still has unique access to the live local.
    unsafe { *result += 1 };
    assert_eq!(value, 4);
    Ok(())
}

#[test]
fn misaligned_views_and_outputs_leave_storage_untouched() {
    let mut words = [7u32; 2];
    let bad = words.as_mut_ptr().wrapping_byte_add(1);
    // SAFETY: all helpers reject misalignment before accessing the words.
    unsafe {
        assert!(view::opt_ref(bad).is_none());
        assert!(view::opt_mut(bad).is_none());
        assert!(view::require_ref(bad, "word").is_err());
        assert!(view::require_mut(bad, "word").is_err());
        assert!(view::slice_i32(bad, 1).is_empty());
        assert!(view::slice_i32_mut(bad, 1).is_empty());
        guard::write_opt(bad, 9);
        guard::copy_opt(&1, bad, 1);
        let mut slot = bad;
        assert!(guard::take_raw_box_opt(&mut slot).is_none());
        assert!(slot.is_null());
    }
    assert_eq!(words, [7; 2]);
}

#[test]
fn uninitialized_buffers_accept_byte_fills_and_typed_prefixes() {
    let mut buf = MaybeUninit::<[u16; 4]>::uninit();
    let p = buf.as_mut_ptr().cast::<u16>();
    // SAFETY: fill initializes every byte before reading. Oversized spans are rejected.
    unsafe {
        zero::fill_bytes(p, 0xab, 4);
        zero::fill_bytes(p, 0, usize::MAX);
        zero::fill_bytes(p, 0, isize::MAX as usize / 2 + 1);
        zero::fill_bytes(p, 0, 0);
        zero::fill_bytes(null_mut::<u16>(), 0, 4);
        guard::write_slice(p, &[3, 4]);
        guard::write_slice(null_mut(), &[3]);
        guard::write_slice(p, &[]);
        assert_eq!(buf.assume_init(), [3, 4, 0xabab, 0xabab]);
    }
}

#[test]
fn zero_sized_ranges_need_no_backing_bytes() {
    let p = core::ptr::dangling_mut::<()>();
    // SAFETY: aligned ZST ranges have byte size zero.
    unsafe {
        zero::fill_bytes(p, 1, usize::MAX);
        assert_eq!(guard::opt_slice(p, usize::MAX).len(), usize::MAX);
        assert_eq!(guard::opt_slice_mut(p, usize::MAX).len(), usize::MAX);
    }
    assert_eq!(
        mem::checked_array_bytes::<()>(isize::MAX as usize).ok(),
        Some(0)
    );
    assert!(mem::checked_array_bytes::<u32>(isize::MAX as usize).is_err());
}

#[test]
fn tail_zeroing_preserves_every_existing_pointer() {
    let mut value = 9;
    let ptr = &raw mut value;
    for old in [0, 1, 3, 4, usize::MAX] {
        let mut entries = [ptr; 3];
        mem::zero_grown_tail(&mut entries, old);
        assert_eq!(
            entries,
            core::array::from_fn(|i| if i < old { ptr } else { null_mut() })
        );
    }
}

#[test]
fn invalid_vec_lengths_do_not_consume_the_allocation() {
    let mut values = core::mem::ManuallyDrop::new(vec![10u32, 20]);
    let (ptr, len, cap) = (values.as_mut_ptr(), values.len(), values.capacity());
    // SAFETY: impossible metadata is rejected. Only the original parts transfer ownership.
    unsafe {
        for (n, c) in [
            (usize::MAX, cap),
            (len, usize::MAX),
            (len, isize::MAX as usize / 4 + 1),
        ] {
            assert_eq!(guard::reclaim_vec(ptr, n, c).capacity(), 0);
        }
        assert_eq!(guard::reclaim_vec(ptr, len, cap), [10, 20]);
    }
}

#[test]
fn c_strings_distinguish_null_empty_non_utf8_and_embedded_nul() {
    let bytes = b"a\xff\0b\0";
    let ptr = bytes.as_ptr().cast();
    // SAFETY: all non-null pointers refer to terminated static byte sequences.
    unsafe {
        assert_eq!(cstr::cstr_bytes(null()), b"");
        assert_eq!(cstr::cstr_bytes_with_nul(null()), b"\0");
        assert_eq!(cstr::cstr_lossy(null()), "");
        assert_eq!(guard::opt_cstr(null()), None);
        assert_eq!(guard::opt_cstr(c"".as_ptr()), Some(""));
        assert_eq!(guard::opt_cstr_bytes(null()), b"");
        assert_eq!(guard::opt_cstr_bytes(ptr), b"a\xff");
        assert_eq!(guard::opt_cstr(ptr), None);
        assert_eq!(guard::cstr_or_empty(ptr), "");
        assert_eq!(guard::cstr_or_empty(c"ok".as_ptr()), "ok");
        assert_eq!(cstr::cstr_bytes(ptr), b"a\xff");
        assert_eq!(cstr::cstr_bytes_with_nul(ptr), b"a\xff\0");
        assert_eq!(cstr::cstr_lossy(ptr), "a\u{fffd}");
    }
    assert_eq!(
        cstr::cstring_lossy(b"\0\0a\0").as_bytes_with_nul(),
        b"  a \0"
    );
}

#[test]
fn raw_and_bounded_c_writes_agree_at_every_prefix() {
    let src = b"abcde";
    for n in 0..=src.len() {
        let mut bounded = [0xff; 7];
        assert_eq!(cstr::write_cstr_buf(&mut bounded[..=n], src), n);
        let mut raw = [0xff; 7];
        // SAFETY: raw has space for the prefix, terminator and sentinel.
        unsafe {
            guard::write_cstr(null_mut(), src);
            guard::write_cstr(raw.as_mut_ptr(), &src[..n]);
        }
        assert_eq!(raw, bounded);
        assert_eq!(raw[n..=n + 1], [0, 0xff]);
    }
}
