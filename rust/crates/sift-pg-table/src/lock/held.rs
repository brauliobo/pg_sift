use crate::leaf::lock::{
    CSiftRowLockTable, LockedStripe, RowLockStripe, StripeGuard, StripeState, rowlock_table_attach, stripe_of,
};
use crate::lock::tier1_settle::{is_idle, key_of, sift_r3_t1_rel_loc, sift_touched_forget};
use core::ops::{Deref, DerefMut};
use sift_abi::HostRel;
use sift_host::SiftError;
use sift_pg_base::pg::shmem::{ShmGuard, ShmReadGuard};
use sift_table_f2::lock::{Rehash, RowLockEntry, RowLockKey, Slot};
/// An entry of the shared row lock table, whose stripe stays locked while this value lives.
#[derive(Debug)]
pub struct HeldEntry<G: StripeGuard> {
    stripe: LockedStripe<G>,
    at: Slot,
}
/// An entry to read: other sessions may read it too.
pub type SharedEntry = HeldEntry<ShmReadGuard<'static, StripeState>>;
/// An entry to change: no other session sees it meanwhile.
pub type ExclusiveEntry = HeldEntry<ShmGuard<'static, StripeState>>;
impl<G: StripeGuard> HeldEntry<G> {
    pub fn of_row(rel: &HostRel, tid: u64) -> Result<Option<Self>, SiftError> {
        let key = key_of(sift_r3_t1_rel_loc(rel), tid);
        Ok(rowlock_table_attach(true)?.and_then(|rows| Self::find(rows, &key)))
    }
    pub fn find(rows: &'static CSiftRowLockTable, key: &RowLockKey) -> Option<Self> {
        let nth = stripe_of(key);
        if rows.is_empty(nth) {
            return None;
        }
        let stripe = rows.acquire(nth);
        let at = stripe.view().find(key)?;
        Some(Self { stripe, at })
    }
}
impl ExclusiveEntry {
    /// Takes the entry out of the table when nothing needs it any more; `xid` had touched it.
    pub fn drop_idle(mut self, xid: u32) {
        drop_idle_at(&mut self.stripe.stripe(), self.at, xid);
    }
}
pub fn drop_idle_at(stripe: &mut RowLockStripe<'_>, at: Slot, xid: u32) {
    let entry = *stripe.view().entry(at);
    if is_idle(&entry) {
        stripe.remove(at, Rehash::Now);
        sift_touched_forget(&entry.key, xid);
    }
}
impl<G: StripeGuard> Deref for HeldEntry<G> {
    type Target = RowLockEntry;
    fn deref(&self) -> &RowLockEntry {
        self.stripe.view().entry(self.at)
    }
}
impl DerefMut for ExclusiveEntry {
    fn deref_mut(&mut self) -> &mut RowLockEntry {
        self.stripe.stripe().into_entry(self.at)
    }
}
