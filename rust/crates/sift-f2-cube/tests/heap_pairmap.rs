//! Integration tests for `#![forbid(unsafe_code)]` algorithms drained from
//! `f2a_cube_ffi` into `sift-f2-cube`: `heap_alg`, `pairmap`, `read_mask`,
//! and `absorbed_alg`.

use sift_f2_cube::read_mask::{
    DictProbeResult, ScopeTimeSpan, rmask_count_ones, rmask_set_bit, rmask_want_span, rmask_words,
    sdict_probe_slots, sdict_rehash_into, sdict_validate_entry, sorted_members_hit,
};
use sift_f2_cube::shape::{scope_year_end, scope_year_start};

#[test]
fn read_mask_sdict_and_year_bounds() {
    let nw = rmask_words(130);
    assert_eq!(nw, 3);
    let mut words = vec![0u64; nw];
    rmask_set_bit(&mut words, 3);
    rmask_set_bit(&mut words, 65);
    rmask_set_bit(&mut words, 129);
    assert_eq!(rmask_count_ones(&words, 130), 3);
    assert!(rmask_want_span(&words, 130, 0, 4));
    assert!(!rmask_want_span(&words, 130, 4, 60));
    assert!(rmask_want_span(&words, 130, 60, 10));
    assert!(rmask_want_span(&words, 130, 128, 10));

    let span = ScopeTimeSpan {
        all: false,
        hi_open: false,
        lo: 100,
        hi: 200,
    };
    assert!(!span.is_empty());
    assert!(span.meets(50, 100));
    assert!(!span.meets(200, 300));
    assert!(sorted_members_hit(&[10, 20, 30], 15, 25));
    assert!(!sorted_members_hit(&[10, 20, 30], 21, 29));

    let items = [b"alpha".as_slice(), b"beta", b"gamma"];
    let mut slots = vec![0u32; 8];
    sdict_rehash_into(&mut slots, 3, |c| c * 3);
    assert_eq!(
        sdict_probe_slots(&slots, 3, |c| items[c as usize] == b"beta"),
        DictProbeResult::Found(1)
    );
    assert!(matches!(
        sdict_probe_slots(&slots, 99, |_| false),
        DictProbeResult::EmptySlot(_)
    ));
    assert_eq!(sdict_validate_entry(100, 2, false, 5, 12), Ok((21, 7)));
    assert!(sdict_validate_entry(100, 2, false, 12, 5).is_err());

    assert!(scope_year_end(2025) > scope_year_start(2025));
    assert_eq!(scope_year_end(2025), scope_year_start(2026));
}
