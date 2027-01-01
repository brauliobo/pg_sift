//! Objects of PostgreSQL behind a pointer that no type shows to be set.

use sift_abi::{HostRel, HostSnap};

pub trait Held {
    const KIND: &'static str;
}

impl Held for HostRel {
    const KIND: &'static str = "relation";
}

impl Held for HostSnap {
    const KIND: &'static str = "snapshot";
}

/// The object behind a pointer from a struct field or a function that could give none. Without one the query fails and
/// the error names the kind and the place of the caller.
///
/// # Safety
/// A pointer that is not null points to an object that stays open or registered for `'a`.
#[inline]
#[track_caller]
pub unsafe fn held<'a, T: Held>(object: *const T) -> &'a T {
    assert!(!object.is_null(), "the {} is missing", T::KIND);
    // SAFETY: it is not null, and the caller answers for the rest.
    unsafe { &*object }
}
