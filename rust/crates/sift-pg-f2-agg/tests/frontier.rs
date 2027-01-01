#![cfg(feature = "host-pg")]

use sift_host::SiftError;
use sift_pg_base::abi::sift_types::CSiftPartDesc;
use sift_pg_base::zero::FromZeros;
use sift_pg_f2_agg::scan::frontier::note_pruned_parts;

#[test]
fn pruned_parts_stop_at_the_first_lookup_error() {
    let mut part = CSiftPartDesc::new_zeroed();
    part.ngranules = 7;
    let error = SiftError::invariant("part lookup failed");
    let parts = [Ok(Some(part)), Ok(None), Err(error.clone()), Ok(Some(part))];
    let mut counts = Vec::new();
    let result = note_pruned_parts(parts.into_iter(), |n| counts.push(n));
    assert_eq!(result, Err(error));
    assert_eq!(counts, [7, 0]);
}
