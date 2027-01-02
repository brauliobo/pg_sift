use crate::f2::storage::l0::uniq::{
    CItemPointerData, CRelFileLocator, CUniqHit, CUniqKey, SIFT_FIB64, SIFT_UNIQ_HITS, SIFT_UNIQ_INLINE_MAX,
    SIFT_UNIQ_LEN_EXTERNAL, SIFT_UNIQ_SHM_BUCKETS, SIFT_UNIQ_SHM_SLOTS, SIFT_UNIQ_SHM_SPARE, SIFT_UNIQ_SHM_STRIPES,
    sift_fmix64, sift_r3_uniq_gate_abort, sift_r3_uniq_step_unlink, sift_r3_uniq_test_dsm_fail_owned,
};
use crate::host::segment::{SegmentKind, SharedState, attach, shortage};
use core::cell::Cell;
use core::ffi::{c_int, c_void};
use core::mem::{offset_of, size_of};
use core::ptr;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_base::backend_cell::StateCell;
use sift_pg_base::pg::lwlock::{LwLock, LwLockHeld, Tranche};
use sift_pg_base::pg::{guard, xact};
use sift_pg_sys::pg;
const SLOTS_PER_STRIPE: usize = SIFT_UNIQ_SHM_SLOTS / SIFT_UNIQ_SHM_STRIPES;
const BUCKETS_PER_STRIPE: usize = SIFT_UNIQ_SHM_BUCKETS / SIFT_UNIQ_SHM_STRIPES;
const STRIPE_BITS: u32 = 8;
const SWEEP_EVERY: u64 = SLOTS_PER_STRIPE as u64;
const SIFT_UNIQ_FREE: u16 = 0;
const SIFT_UNIQ_ACTIVE: u16 = 1;
#[repr(C, align(64))]
struct Stripe {
    lock: LwLock,
    free_head: Cell<u32>,
    used: Cell<u32>,
    swept_at: Cell<u64>,
}
#[repr(C, align(64))]
struct Entry {
    locator: Cell<CRelFileLocator>,
    key_hash: Cell<u32>,
    key_fp64: Cell<u64>,
    xid: Cell<u32>,
    prev_slot: Cell<u32>,
    heap_tid: Cell<u64>,
    inline_key: Cell<[u8; SIFT_UNIQ_INLINE_MAX]>,
    inline_len: Cell<u16>,
    state: Cell<u16>,
    next_slot: Cell<u32>,
}
const _: () = assert!(size_of::<Stripe>() == 64 && size_of::<Entry>() == 64);
/// Keys that running transactions have added to unique indexes. The lock of a stripe orders its buckets, the entries in them and its free
/// list; the lock of `spare`, taken after it, orders the free list of the spare slots. Links are slot numbers from 1 on, 0 ends a list.
#[repr(C, align(64))]
struct Registry {
    stripe: [Stripe; SIFT_UNIQ_SHM_STRIPES],
    spare: Stripe,
    bucket: [Cell<u32>; SIFT_UNIQ_SHM_BUCKETS],
    slot: [Entry; SIFT_UNIQ_SHM_SLOTS + SIFT_UNIQ_SHM_SPARE],
}
// SAFETY: only cells and locks, all of integers, which accept any bytes.
unsafe impl SharedState for Registry {
    fn segment() -> SegmentKind {
        SegmentKind { name: c"sift_f2_uniq_registry", locks: c"SiftUniqReg", zeroed: offset_of!(Registry, slot) }
    }
    fn init(&self, tranche: Tranche) {
        self.stripe.iter().chain([&self.spare]).for_each(|s| s.lock.init(tranche));
    }
}
#[derive(Copy, Clone)]
struct Owned {
    slot: u32,
    stripe: u32,
    xid: u32,
    subid: u32,
    locator: CRelFileLocator,
}
sift_pg_base::pg_backend_local! {
    static REGISTRY: Cell<Option<&'static Registry>> = const { Cell::new(None) };
    static WATCHED: Cell<bool> = const { Cell::new(false) };
    static OWNED: StateCell<Vec<Owned>> = const { StateCell::new(Vec::new()) };
}
#[inline]
fn stripe_of(hash: u32) -> usize {
    (hash as usize) & (SIFT_UNIQ_SHM_STRIPES - 1)
}
#[inline]
fn bucket_of(hash: u32) -> usize {
    let sub = ((hash >> STRIPE_BITS) as usize) & (BUCKETS_PER_STRIPE - 1);
    (stripe_of(hash) * BUCKETS_PER_STRIPE) | sub
}
fn registry() -> Result<&'static Registry, SiftError> {
    if REGISTRY.get().is_none() {
        REGISTRY.set(attach()?);
    }
    REGISTRY.get().ok_or_else(|| {
        SiftError::oom(
            format!("could not map the registry of the keys of UNIQUE sift_col indexes: {}", shortage()),
            "Make room for dynamic shared memory (dynamic_shared_memory_type, the size of /dev/shm).",
        )
    })
}
impl Entry {
    fn is(&self, k: &CUniqKey) -> bool {
        let same = self.key_hash.get() == k.hash && self.key_fp64.get() == k.fp64 && self.inline_len.get() == k.len;
        if !same || self.locator.get() != k.locator {
            return false;
        }
        k.len == SIFT_UNIQ_LEN_EXTERNAL || self.inline_key.get()[..k.len as usize] == k.bytes[..k.len as usize]
    }
    fn active(&self) -> bool {
        self.state.get() == SIFT_UNIQ_ACTIVE
    }
}
impl Stripe {
    fn push_free(&self, u: &Registry, i: u32) {
        u.slot[i as usize].next_slot.set(self.free_head.replace(i + 1));
    }
    /// A slot number from 1 on, or 0 when the `count` slots after `first` are taken.
    fn take_free(&self, u: &Registry, first: usize, count: usize) -> u32 {
        let (head, used) = (self.free_head.get(), self.used.get());
        if head != 0 {
            self.free_head.set(u.slot[head as usize - 1].next_slot.get());
            return head;
        }
        if used as usize >= count {
            return 0;
        }
        self.used.set(used + 1);
        first as u32 + used + 1
    }
}
impl Registry {
    fn chain(&self, bucket: usize) -> impl Iterator<Item = (u32, &Entry)> {
        let mut link = self.bucket[bucket].get();
        core::iter::from_fn(move || {
            let i = link.checked_sub(1)?;
            let e = &self.slot[i as usize];
            link = e.next_slot.get();
            Some((i, e))
        })
    }
    fn entry_free(&self, i: u32) {
        sift_r3_uniq_step_unlink();
        let e = &self.slot[i as usize];
        let (hash, prev, next) = (e.key_hash.get(), e.prev_slot.get(), e.next_slot.get());
        if prev != 0 {
            self.slot[prev as usize - 1].next_slot.set(next);
        } else {
            self.bucket[bucket_of(hash)].set(next);
        }
        if next != 0 {
            self.slot[next as usize - 1].prev_slot.set(prev);
        }
        e.state.set(SIFT_UNIQ_FREE);
        if (i as usize) < SIFT_UNIQ_SHM_SLOTS {
            self.stripe[stripe_of(hash)].push_free(self, i);
        } else {
            let _held = self.spare.lock.lock();
            self.spare.push_free(self, i);
        }
    }
    fn take_own(&self, st_idx: usize) -> u32 {
        self.stripe[st_idx].take_free(self, st_idx * SLOTS_PER_STRIPE, SLOTS_PER_STRIPE)
    }
    fn take_spare(&self) -> u32 {
        let _held = self.spare.lock.lock();
        self.spare.take_free(self, SIFT_UNIQ_SHM_SLOTS, SIFT_UNIQ_SHM_SPARE)
    }
    fn sweep_ended(&self, st_idx: usize) -> Result<(), SiftError> {
        let at = xact::completion_count();
        let stripe = &self.stripe[st_idx];
        let buckets = st_idx * BUCKETS_PER_STRIPE..(st_idx + 1) * BUCKETS_PER_STRIPE;
        let mut xids: Vec<u32> = Vec::new();
        let held = stripe.lock.share();
        for b in buckets.clone() {
            xids.extend(self.chain(b).filter(|(_, e)| e.active()).map(|(_, e)| e.xid.get()));
        }
        drop(held);
        xids.sort_unstable();
        xids.dedup();
        let mut ended = Vec::with_capacity(xids.len());
        for xid in xids {
            if !xact::xid_runs(xid)? {
                ended.push(xid);
            }
        }
        let _held = stripe.lock.lock();
        stripe.swept_at.set(at);
        for b in buckets {
            for (i, e) in self.chain(b) {
                if e.active() && ended.binary_search(&e.xid.get()).is_ok() {
                    self.entry_free(i);
                }
            }
        }
        Ok(())
    }
    /// The locked stripe with a slot number from 1 on, or 0 when no slot is free.
    fn reserve_slot(&self, st_idx: usize) -> Result<(LwLockHeld<'_>, u32), SiftError> {
        let stripe = &self.stripe[st_idx];
        let held = stripe.lock.lock();
        let i = self.take_own(st_idx);
        if i != 0 {
            return Ok((held, i));
        }
        let (ended, swept) = (xact::completion_count(), stripe.swept_at.get());
        if ended.wrapping_sub(swept) < SWEEP_EVERY {
            let spare = self.take_spare();
            if spare != 0 {
                return Ok((held, spare));
            }
        }
        if ended == swept {
            return Ok((held, 0));
        }
        drop(held);
        self.sweep_ended(st_idx)?;
        let held = stripe.lock.lock();
        let i = self.take_own(st_idx);
        Ok((held, if i != 0 { i } else { self.take_spare() }))
    }
}
fn owned_release_where<F: Fn(&Owned) -> bool>(first: usize, pick: F) {
    let mut to_drop = OWNED.with_data(|owned| {
        if first >= owned.len() {
            return Vec::new();
        }
        let mut kept = first;
        for n in first..owned.len() {
            if !pick(&owned[n]) {
                owned.swap(kept, n);
                kept += 1;
            }
        }
        owned.split_off(kept)
    });
    let Some(u) = REGISTRY.get() else { return };
    if to_drop.len() > 4 {
        sift_host::sort::sort_by_key(&mut to_drop, |o| o.stripe);
    }
    for grp in to_drop.chunk_by(|a, b| a.stripe == b.stripe) {
        let _held = u.stripe[grp[0].stripe as usize].lock.lock();
        for item in grp {
            let e = &u.slot[item.slot as usize];
            if e.active() && e.xid.get() == item.xid {
                u.entry_free(item.slot);
            }
        }
    }
}
impl CUniqKey {
    pub fn new(locator: CRelFileLocator, hash: u32) -> Self {
        Self { locator, hash, fp64: SIFT_FIB64, ..Default::default() }
    }
    /// Adds a column: its hash, and its bytes when they decide alone whether two values are equal.
    pub fn add(&mut self, hash: u64, bytes: Option<&[u8]>) {
        let mixed = hash.wrapping_add(SIFT_FIB64).wrapping_add(self.fp64 << 6).wrapping_add(self.fp64 >> 2);
        self.fp64 = sift_fmix64(self.fp64 ^ mixed);
        let at = usize::from(self.len);
        match bytes.and_then(|from| Some((from, self.bytes.get_mut(at..at + from.len())?))) {
            Some((from, to)) => {
                to.copy_from_slice(from);
                self.len += from.len() as u16;
            }
            None => self.len = SIFT_UNIQ_LEN_EXTERNAL,
        }
    }
}
pub fn sift_uniq_shm_release(locator: &CRelFileLocator) {
    owned_release_where(0, |o| o.locator == *locator);
}
fn end_transaction() {
    owned_release_where(0, |_| true);
    OWNED.with_data(|s| s.clear());
}
fn end_subtransaction(is_abort: bool, own: u32, parent: u32) {
    let first = OWNED.with_data(|s| s.iter().rposition(|o| o.subid != own).map_or(0, |at| at + 1));
    if is_abort {
        sift_r3_uniq_gate_abort();
        owned_release_where(first, |_| true);
    } else {
        OWNED.with_data(|s| s[first..].iter_mut().for_each(|o| o.subid = parent));
    }
}
/// # Safety
/// Called by PostgreSQL before the backend exits.
extern "C" fn on_exit(_code: c_int, _arg: usize) {
    owned_release_where(0, |_| true);
}
/// # Safety
/// Called by PostgreSQL with an event of a transaction.
unsafe extern "C" fn on_xact(event: c_int, _arg: *mut c_void) {
    if [pg::XactEvent::XACT_EVENT_COMMIT, pg::XactEvent::XACT_EVENT_PREPARE, pg::XactEvent::XACT_EVENT_ABORT]
        .iter()
        .any(|ends| ends.0 as c_int == event)
    {
        end_transaction();
    }
}
/// # Safety
/// Called by PostgreSQL with an event of a subtransaction.
unsafe extern "C" fn on_subxact(event: c_int, own: u32, parent: u32, _arg: *mut c_void) {
    let is_abort = event == pg::SubXactEvent::SUBXACT_EVENT_ABORT_SUB.0 as c_int;
    if is_abort || event == pg::SubXactEvent::SUBXACT_EVENT_COMMIT_SUB.0 as c_int {
        end_subtransaction(is_abort, own, parent);
    }
}
/// Releases the entries of this backend when their transactions end.
fn watch_transactions() -> Result<(), SiftError> {
    guard(|| (crate::host::bindings().crt.sift_xact_touch)())?;
    if !WATCHED.get() {
        // SAFETY: the callbacks are static and need no argument.
        guard(|| unsafe { (crate::host::bindings().crt.sift_shm_register_before_exit)(on_exit, 0) })?;
        guard(|| (crate::host::bindings().crt.sift_xact_callback)(Some(on_xact), ptr::null_mut()))?;
        guard(|| (crate::host::bindings().crt.sift_subxact_callback)(Some(on_subxact), ptr::null_mut()))?;
        WATCHED.set(true);
    }
    Ok(())
}
/// The entries of this key whose transactions still run. Entries of ended ones go.
pub(crate) fn uniq_shm_probe(k: &CUniqKey) -> Result<Vec<CUniqHit>, SiftError> {
    let u = registry()?;
    let stripe = &u.stripe[stripe_of(k.hash)];
    let mut found: Vec<(u32, CUniqHit)> = Vec::with_capacity((2 * SIFT_UNIQ_HITS) as usize);
    let held = stripe.lock.share();
    for (i, e) in u.chain(bucket_of(k.hash)).filter(|(_, e)| e.is(k)) {
        let tid = CItemPointerData::from_u64(e.heap_tid.get());
        let external = e.inline_len.get() == SIFT_UNIQ_LEN_EXTERNAL;
        found.push((i, CUniqHit { xid: e.xid.get(), tid, external, _pad: 0 }));
    }
    drop(held);
    let mut hits = Vec::with_capacity(found.len());
    let mut ended = Vec::new();
    for (i, hit) in found {
        if xact::xid_runs(hit.xid)? {
            hits.push(hit);
        } else {
            ended.push((i, hit.xid));
        }
    }
    if !ended.is_empty() {
        let _held = stripe.lock.lock();
        for (i, xid) in ended {
            let e = &u.slot[i as usize];
            if e.active() && e.xid.get() == xid && e.is(k) {
                u.entry_free(i);
            }
        }
    }
    Ok(hits)
}
pub(crate) fn uniq_shm_reserve(k: &CUniqKey, xid: u32, tid: CItemPointerData) -> Result<bool, SiftError> {
    let u = registry()?;
    watch_transactions()?;
    if sift_r3_uniq_test_dsm_fail_owned() {
        return Err(SiftError::oom("could not list the unique key entries of the transaction (test)", String::new()));
    }
    OWNED.with_data(|s| s.reserve(1));
    let st_idx = stripe_of(k.hash);
    let (_held, link) = u.reserve_slot(st_idx)?;
    let Some(slot) = link.checked_sub(1) else { return Ok(false) };
    let head = u.bucket[bucket_of(k.hash)].replace(link);
    let e = &u.slot[slot as usize];
    e.locator.set(k.locator);
    e.key_hash.set(k.hash);
    e.key_fp64.set(k.fp64);
    e.xid.set(xid);
    e.prev_slot.set(0);
    e.heap_tid.set(tid.to_u64());
    e.inline_key.set(k.bytes);
    e.inline_len.set(k.len);
    e.state.set(SIFT_UNIQ_ACTIVE);
    e.next_slot.set(head);
    if head != 0 {
        u.slot[head as usize - 1].prev_slot.set(link);
    }
    let subid = xact::current_subxact();
    OWNED.with_data(|s| s.push(Owned { slot, stripe: st_idx as u32, xid, subid, locator: k.locator }));
    Ok(true)
}
pub extern "C" fn sift_r3_uniq_shm_test_active(out: &mut i64, err: Option<&mut SiftErrBuf>) -> SiftStatus {
    unsafe {
        crate::guard::run_ffi(err.map_or(ptr::null_mut(), ptr::from_mut), || {
            *out = registry()?.slot.iter().filter(|e| e.active()).count() as i64;
            Ok(())
        })
    }
}
pub extern "C" fn sift_r3_uniq_shm_test_sweep(stripe: c_int, err: Option<&mut SiftErrBuf>) -> SiftStatus {
    unsafe {
        crate::guard::run_ffi(err.map_or(ptr::null_mut(), ptr::from_mut), || {
            registry()?.sweep_ended(stripe as usize)?;
            Ok(())
        })
    }
}
