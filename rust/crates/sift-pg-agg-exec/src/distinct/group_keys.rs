use crate::group::abi::CAggSet;
use crate::group::dist::{DistKeyHdr, group_key_equal};
use core::mem::offset_of;
use core::ptr;
use sift_host::SiftError;
use sift_pg_base::hash::hash_bytes_seeded;

const HASH_AT: usize = offset_of!(DistKeyHdr, hash);

/// How a distinct counter hashes and compares the group in front of its keys.
#[derive(Copy, Clone, Debug)]
pub struct GroupKeys {
    set: *const CAggSet,
}

impl GroupKeys {
    /// Groups that are equal when their bytes are.
    pub const BYTES: Self = Self { set: ptr::null() };

    /// Groups that the types of the keys of `set` compare. Their keys store a hash.
    ///
    /// # Safety
    /// `set` is an open set of groups and outlives each copy of the result.
    pub const unsafe fn of_set(set: *const CAggSet) -> Self {
        Self { set }
    }

    #[inline]
    pub const fn are_bytes(self) -> bool {
        self.set.is_null()
    }

    #[inline]
    pub fn stored_hash(self, key: &[u8]) -> Option<u64> {
        if self.are_bytes() {
            return None;
        }
        let mut hash = [0; 8];
        hash.copy_from_slice(&key[HASH_AT..HASH_AT + 8]);
        Some(u64::from_ne_bytes(hash))
    }

    #[inline]
    pub fn hash(self, group: &[u8]) -> u64 {
        self.stored_hash(group).unwrap_or_else(|| hash_bytes_seeded(group, 0))
    }

    /// Whether two keys are equal.
    ///
    /// # Safety
    /// Unless the groups are bytes, the set of groups wrote both keys.
    pub unsafe fn equal(self, a: &[u8], b: &[u8]) -> Result<bool, SiftError> {
        // SAFETY: the set is open, and it wrote the keys.
        unsafe { group_key_equal(self.set, a, b) }
    }
}
