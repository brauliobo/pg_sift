use super::*;
use core::ops::Deref;
use sift_pg_base::pg::server::{dsa_free, dsa_get_address};
use sift_pg_sys::pg::IsTransactionState;
use sift_table_f2::lock::{PageKind, Pages, RowLockChunk, StripeMut, StripeRef};
sift_pg_base::pg_backend_local! {
    static ROWS: Cell<Option<&'static CSiftRowLockTable>> = const { Cell::new(None) };
    static AREA: Cell<Option<&'static sift_abi::PgDsaArea>> = const { Cell::new(None) };
    /// Pages that a stripe gave back; each one names the next, and they are freed once its lock is.
    static EMPTIED: Cell<u64> = const { Cell::new(0) };
    static SPARE: Cell<u64> = const { Cell::new(0) };
}
/// The pages past the tables of the stripes, as far as this backend has mapped them.
#[derive(Debug)]
pub struct AreaPages(Option<&'static sift_abi::PgDsaArea>);
impl AreaPages {
    fn page_cell<T: PageKind>(&self, at: u64) -> &UnsafeCell<T> {
        unsafe {
            let area = self.0.filter(|_| at != 0).map_or(ptr::null_mut(), |area| area.as_ptr());
            assert!(!area.is_null(), "a page of the row locks that is not mapped");
            // SAFETY: the area is mapped, and page numbers come from the stripes, which name only pages of it.
            let address = dsa_get_address(area, at);
            &*address.cast()
        }
    }
    fn free(&self, at: u64) {
        if let (Some(area), Some(rows)) = (self.0, ROWS.get()) {
            // SAFETY: the page belongs to this backend alone: no stripe names it.
            unsafe { dsa_free(area.as_ptr(), at) };
            rows.chunks_out.fetch_sub(1, Ordering::SeqCst);
        }
    }
}
impl Pages for AreaPages {
    fn is_mapped(&self) -> bool {
        self.0.is_some()
    }
    fn page<T: PageKind>(&self, at: u64) -> &T {
        // SAFETY: a page has the size of every kind, any bytes are a value of one, and the stripe that names it is
        // locked while `self` is in use.
        unsafe { &*self.page_cell(at).get() }
    }
    fn page_mut<T: PageKind>(&mut self, at: u64) -> &mut T {
        // SAFETY: as above; the stripe is locked exclusively.
        unsafe { &mut *self.page_cell(at).get() }
    }
    fn take_spare(&mut self) -> u64 {
        SPARE.replace(0)
    }
    fn give_back(&mut self, at: u64) {
        self.page_mut::<RowLockChunk>(at).next = EMPTIED.replace(at);
    }
}
fn free_emptied() {
    let pages = AreaPages(AREA.get());
    while EMPTIED.get() != 0 {
        let at = EMPTIED.get();
        EMPTIED.set(pages.page::<RowLockChunk>(at).next);
        pages.free(at);
    }
}
pub fn rowlock_area_mapped() -> bool {
    AREA.get().is_some()
}
pub fn rowlock_has_spare() -> bool {
    SPARE.get() != 0
}
/// Frees the pages that this backend did not use.
pub fn rowlock_chunks_release() {
    free_emptied();
    let spare = SPARE.replace(0);
    if spare != 0 {
        AreaPages(AREA.get()).free(spare);
    }
}
pub fn stripe_of(k: &RowLockKey) -> usize {
    let loc = k.locator;
    let mut bytes = [0; 24];
    bytes[..4].copy_from_slice(&loc.spc_oid.to_ne_bytes());
    bytes[4..8].copy_from_slice(&loc.db_oid.to_ne_bytes());
    bytes[8..12].copy_from_slice(&loc.rel_number.to_ne_bytes());
    bytes[12..16].copy_from_slice(&k.pad.to_ne_bytes());
    bytes[16..].copy_from_slice(&k.tid.to_ne_bytes());
    let hash = sift_pg_base::hash::hash_bytes(&bytes);
    hash as usize % SIFT_ROWLOCK_PARTITIONS
}
/// The table this backend has attached, if it has.
pub fn rowlock_table() -> Option<&'static CSiftRowLockTable> {
    ROWS.get()
}
/// The shared table of the row locks; `None` when it does not exist and `create` is false or there is no room for it.
pub fn rowlock_table_attach(create: bool) -> Result<Option<&'static CSiftRowLockTable>, SiftError> {
    if ROWS.get().is_none() {
        ROWS.set(crate::lock::esc::attach_shm_impl(create)?.map(RowLockShm::rows));
    }
    let rows = ROWS.get();
    if let Some(rows) = rows {
        rows.map_area();
    }
    Ok(rows)
}
impl CSiftRowLockTable {
    /// Maps the pages when there are any.
    pub fn map_area(&self) {
        if AREA.get().is_none() && self.area_handle.load(Ordering::SeqCst) != 0 && IsTransactionState() {
            self.ensure_area(true);
        }
    }
    fn ensure_area(&self, create: bool) {
        if AREA.get().is_none() {
            AREA.set(self.open_area(create));
        }
    }
    fn open_area(&self, create: bool) -> Option<&'static sift_abi::PgDsaArea> {
        let is_made = || self.area_handle.load(Ordering::SeqCst) != 0;
        let mut area = None;
        if create && !is_made() {
            let _making = self.area_lock.lock();
            if !is_made() {
                area = crate::leaf::lock_ovf_dsa_area(&self.area_handle, self.area_lock.tranche(), true, true);
            }
        }
        if area.is_none() && is_made() {
            area = crate::leaf::lock_ovf_dsa_area(&self.area_handle, self.area_lock.tranche(), false, create);
        }
        area
    }
    /// Has a page ready for a stripe that needs one; false when the server has no memory for it.
    pub fn take_spare(&self) -> bool {
        unsafe {
            if SPARE.get() == 0 {
                self.ensure_area(true);
                if let Some(area) = AREA.get() {
                    let at = sift_pg_sys::pg::dsa_allocate_extended(
                        area.as_ptr().cast(),
                        size_of::<RowLockChunk>(),
                        sift_pg_sys::pg::DSA_ALLOC_NO_OOM,
                    );
                    SPARE.set(at);
                    self.chunks_out.fetch_add(u32::from(at != 0), Ordering::SeqCst);
                }
            }
            sift_pg_base::pg::frame::global::result(|| sift_f2_pg_point(c"sift-rowlock-spare-taken"));
            SPARE.get() != 0
        }
    }
    pub fn chunks_out(&self) -> u32 {
        self.chunks_out.load(Ordering::Relaxed)
    }
    /// Read without the lock: an entry that this backend has to see was there before it came here.
    pub fn is_empty(&self, stripe: usize) -> bool {
        let empty = self.hdr[stripe].total_n.load(Ordering::Relaxed) == 0;
        fence(Ordering::Acquire);
        empty
    }
    /// Who holds it grows the holders past the room of an entry of the stripe.
    pub fn grow_lock(&self, stripe: usize) -> &ShmLock<()> {
        &self.grow_lock[stripe]
    }
    /// The oldest committed update that the stripe keeps, when the end of this transaction may release it.
    pub fn kept_at_end(&self, stripe: usize, touched: bool, xmin: u32) -> u64 {
        let kept = self.kept[stripe].load(Ordering::Relaxed);
        if kept != 0 && (touched || sift_abi::xid::xid_precedes_or_equals(xmin, kept as u32)) { kept } else { 0 }
    }
    pub fn read(&'static self, stripe: usize) -> SharedStripe {
        self.acquire(stripe)
    }
    pub fn write(&'static self, stripe: usize) -> ExclusiveStripe {
        self.acquire(stripe)
    }
    pub fn try_write(&'static self, stripe: usize) -> Option<ExclusiveStripe> {
        self.hdr[stripe].state.try_lock().map(|state| LockedStripe::taken(self, stripe, state))
    }
    pub fn acquire<G: StripeGuard>(&'static self, stripe: usize) -> LockedStripe<G> {
        let wait = || LockedStripe::taken(self, stripe, G::wait(&self.hdr[stripe].state));
        let held = wait();
        if held.pages.is_mapped() || held.state.overflow == 0 || !IsTransactionState() {
            return held;
        }
        drop(held);
        self.ensure_area(false);
        wait()
    }
}
/// A way to hold the lock of a stripe.
pub trait StripeGuard: Deref<Target = StripeState> + 'static {
    fn wait(lock: &'static ShmLock<StripeState>) -> Self;
}
impl StripeGuard for ShmReadGuard<'static, StripeState> {
    fn wait(lock: &'static ShmLock<StripeState>) -> Self {
        lock.read()
    }
}
impl StripeGuard for ShmGuard<'static, StripeState> {
    fn wait(lock: &'static ShmLock<StripeState>) -> Self {
        lock.lock()
    }
}
/// A stripe of the table that stays locked while this value lives.
#[derive(Debug)]
pub struct LockedStripe<G: StripeGuard> {
    rows: &'static CSiftRowLockTable,
    stripe: usize,
    pages: AreaPages,
    state: G,
    _after_unlock: FreeEmptied,
}
/// Frees the pages that a stripe gave back; as the last field, it does so when the stripe is unlocked.
#[derive(Debug)]
struct FreeEmptied;
impl Drop for FreeEmptied {
    fn drop(&mut self) {
        free_emptied();
    }
}
/// A stripe to read: other sessions may read it too.
pub type SharedStripe = LockedStripe<ShmReadGuard<'static, StripeState>>;
/// A stripe to change: no other session sees it meanwhile.
pub type ExclusiveStripe = LockedStripe<ShmGuard<'static, StripeState>>;
/// What an [`ExclusiveStripe`] lets change.
pub type RowLockStripe<'a> = StripeMut<'a, AreaPages>;
impl<G: StripeGuard> LockedStripe<G> {
    fn taken(rows: &'static CSiftRowLockTable, stripe: usize, state: G) -> Self {
        Self { rows, stripe, pages: AreaPages(AREA.get()), state, _after_unlock: FreeEmptied }
    }
    pub fn view(&self) -> StripeRef<'_, AreaPages> {
        StripeRef {
            // SAFETY: the stripe is locked, and this value lends nothing to change while it lends this.
            entries: unsafe { &*self.rows.entries[self.stripe].get() },
            tags: &self.state.tags,
            table_n: self.state.table_n,
            overflow: self.state.overflow,
            pages: &self.pages,
        }
    }
}
impl ExclusiveStripe {
    pub fn stripe(&mut self) -> RowLockStripe<'_> {
        let state = &mut *self.state;
        StripeMut {
            // SAFETY: the stripe is locked exclusively, and this value lends nothing else meanwhile.
            entries: unsafe { &mut *self.rows.entries[self.stripe].get() },
            tags: &mut state.tags,
            table_n: &mut state.table_n,
            overflow: &mut state.overflow,
            total_n: &self.rows.hdr[self.stripe].total_n,
            kept: &self.rows.kept[self.stripe],
            pages: &mut self.pages,
        }
    }
}
