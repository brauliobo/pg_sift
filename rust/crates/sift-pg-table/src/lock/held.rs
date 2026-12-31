use crate::common::LW_SHARED;
use crate::leaf::lock::CSiftRowLockTable;
use crate::lock::ovf::{sift_rowlock_find_tagged, sift_rowlock_remove_tagged, sift_rowlock_stripe_acquire};
use crate::lock::tier1_settle::{
    LW_EXCLUSIVE, is_idle, key_of, sift_r3_t1_rel_loc, sift_r3_t1_stripe_empty, sift_r3_t1_stripe_of,
    sift_touched_forget, stripe_unlock, tier1_ready,
};
use core::ffi::c_int;
use core::ops::{Deref, DerefMut};
use core::ptr::{self, NonNull};
use sift_abi::HostRel;
use sift_host::SiftError;
use sift_table_f2::lock::{RowLockEntry, RowLockKey};
/// An entry of the shared row lock table, whose stripe stays locked while this value lives.
#[derive(Debug)]
pub struct HeldEntry<const WRITE: bool> {
    rows: *mut CSiftRowLockTable,
    stripe: c_int,
    entry: NonNull<RowLockEntry>,
    tag: *mut u8,
}
/// An entry to read: other sessions may read it too.
pub type SharedEntry = HeldEntry<false>;
/// An entry to change: no other session sees it meanwhile.
pub type ExclusiveEntry = HeldEntry<true>;
impl<const WRITE: bool> HeldEntry<WRITE> {
    pub fn of_row(rel: &HostRel, tid: u64) -> Result<Option<Self>, SiftError> {
        let rows = tier1_ready()?;
        // SAFETY: a table that is not null stays mapped for the life of the backend.
        Ok(if rows.is_null() {
            None
        } else {
            unsafe { Self::find(rows, &key_of(sift_r3_t1_rel_loc(rel.as_ptr()), tid)) }
        })
    }
    /// # Safety
    /// `rows` is the mapped table of the row locks.
    pub unsafe fn find(rows: *mut CSiftRowLockTable, key: &RowLockKey) -> Option<Self> {
        let (stripe, mut tag) = (sift_r3_t1_stripe_of(key), ptr::null_mut());
        // SAFETY: the table is mapped, and the entry is searched and kept only under the lock of its stripe.
        unsafe {
            if sift_r3_t1_stripe_empty(rows, stripe) {
                return None;
            }
            sift_rowlock_stripe_acquire(rows, stripe, if WRITE { LW_EXCLUSIVE } else { LW_SHARED });
            let entry = NonNull::new(sift_rowlock_find_tagged(rows, stripe, key, &mut tag));
            if entry.is_none() {
                stripe_unlock(rows, stripe);
            }
            entry.map(|entry| Self { rows, stripe, entry, tag })
        }
    }
}
impl ExclusiveEntry {
    /// Takes the entry out of the table when nothing needs it any more; `xid` had touched it.
    pub fn drop_idle(self, xid: u32) {
        // SAFETY: the entry and its tag were found under the exclusive lock that is still held.
        unsafe { drop_idle_at(self.rows, self.stripe, self.entry.as_ptr(), self.tag, xid) };
    }
}
/// # Safety
/// `entry` and `tag` were found in `stripe` under its exclusive lock, which the caller still holds.
pub unsafe fn drop_idle_at(
    rows: *mut CSiftRowLockTable,
    stripe: c_int,
    entry: *mut RowLockEntry,
    tag: *mut u8,
    xid: u32,
) {
    // SAFETY: as above; the key is read before the entry goes.
    unsafe {
        if is_idle(&*entry) {
            let key = (*entry).key;
            sift_rowlock_remove_tagged(rows, stripe, entry, tag);
            sift_touched_forget(&key, xid);
        }
    }
}
impl<const WRITE: bool> Deref for HeldEntry<WRITE> {
    type Target = RowLockEntry;
    fn deref(&self) -> &RowLockEntry {
        // SAFETY: the stripe is locked, so nobody changes or moves the entry.
        unsafe { self.entry.as_ref() }
    }
}
impl DerefMut for ExclusiveEntry {
    fn deref_mut(&mut self) -> &mut RowLockEntry {
        // SAFETY: the stripe is locked exclusively.
        unsafe { self.entry.as_mut() }
    }
}
impl<const WRITE: bool> Drop for HeldEntry<WRITE> {
    fn drop(&mut self) {
        stripe_unlock(self.rows, self.stripe);
    }
}
