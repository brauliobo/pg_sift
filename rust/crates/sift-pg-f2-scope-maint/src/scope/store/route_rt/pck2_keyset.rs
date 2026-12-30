use crate::pg::check_interrupts;
use sift_host::SiftError;

pub(super) use sift_f2_scope_store::pck2_keyset::{
    KeyMemberSet, PCK2_KEY_INDEX_MAX_MEMBERS, PCK2_KEY_INDEX_MAX_SPAN,
};

pub(super) fn probe_key_member_set(
    set: &KeyMemberSet,
    members: &[i64],
    keep: &mut [bool],
) -> Result<(), SiftError> {
    set.probe_slice_with(members, keep, check_interrupts)
}
