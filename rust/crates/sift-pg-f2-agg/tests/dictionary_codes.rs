#![cfg(feature = "host-pg")]

use core::ptr;
use sift_abi::SiftStatus;
use sift_pg_agg_exec::CSiftGranuleDict;
use sift_pg_f2_agg::preagg::cells::dict_code;

fn dict(n: u32) -> CSiftGranuleDict {
    CSiftGranuleDict { n, off: ptr::null(), bytes: ptr::null(), part: false, gcx_gen: 0 }
}

#[test]
fn stored_codes_resolve_only_inside_the_dictionary() {
    for (key, n, code) in [(0, 1, 0), (2, 3, 2), (i64::from(u32::MAX) - 1, u32::MAX, u32::MAX - 1)] {
        assert_eq!(dict_code(key, &dict(n)).unwrap(), code);
    }
    for (key, n) in [(0, 0), (3, 3), (-1, 3), (1 << 32, 3)] {
        assert_eq!(dict_code(key, &dict(n)).unwrap_err().status(), SiftStatus::ErrCorruptData);
    }
}

#[test]
fn zone_attribute_without_dictionary_only_projects_scalar_values() {
    use sift_f2_agg::two_abi_consts::{TWO_SVEC_I32, TWO_SVEC_STRVIEW};
    use sift_pg_f2_agg::two::fold::native_attr;
    unsafe {
        assert_eq!(native_attr(TWO_SVEC_I32, None, 42).unwrap().words, [42, 0]);
        assert!(native_attr(TWO_SVEC_STRVIEW, None, 0).is_none());
    }
}
