//! A hash table in shared memory. Every shard has its own lock, and the nodes are in a dynamic area
//! that stays until the server stops.

use crate::abi::consts::INVALID_DSA_POINTER;
use crate::abi::consts::SIFT_DHASH_SHARDS;
use crate::common::DsaAttachReq;
use crate::crt::host::pg;
use crate::crt::host::shm::{sift_shm_host_dsa_detach, sift_shm_host_mcxt_delete};
use crate::pg::externs::{sift_shm_host_dsa_addr, sift_shm_host_dsa_alloc_zero_nooom, sift_shm_host_dsa_free};
use crate::shm::segments::AreaState;
use core::cell::Cell;
use core::ffi::{c_char, c_int, c_void};
use core::marker::PhantomData;
use core::ptr;
use core::sync::atomic::{AtomicU32, Ordering};
use sift_abi::PgDsaArea;
use sift_host::SiftError;
use sift_host::pg_consts_shared::MAXIMUM_ALIGNOF;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_pg_base::pg::frame::global as pg_global;
use sift_pg_base::pg::guard;
use sift_pg_base::pg::shmem::{CacheLine, ShmLock};
use sift_pg_base::zero::zero_slice;
use sift_shm::slot_math::{DHashLayout, dhash_bucket_idx, dhash_next_nbuckets, dhash_shard_idx};

pub use sift_pg_f2_storage::host::CDHashPin;
pub use sift_pg_table::types::CDHashLocal;
pub(crate) use sift_pg_table::types::{MatchFn, MutateFn, VisitFn};

type InitValFn = Option<unsafe extern "C" fn(*mut c_void, *mut c_void)>;

/// A pointer to a node of the same shard, or none. Only this module writes one, under the lock of the shard.
#[repr(transparent)]
#[derive(Debug)]
struct Link(Cell<u64>);

/// The key and the value follow it.
#[repr(C)]
#[derive(Debug)]
struct DHashNode {
    at: u64,
    next: Link,
    hash: u64,
    refs: AtomicU32,
}
const _: () = assert!(size_of::<DHashNode>() == 32);

/// `buckets` points to `nbuckets` links, a power of two, or is none.
#[repr(C)]
#[derive(Debug)]
struct DHashShard {
    buckets: u64,
    nbuckets: u32,
    entries: u32,
}

/// `SiftShmDHashCtrl` of C.
#[repr(C)]
#[derive(Debug)]
pub(crate) struct DHashCtrl {
    tranche: c_int,
    key_size: u32,
    val_size: u32,
    area: AreaState,
    shards: [CacheLine<ShmLock<DHashShard>>; SIFT_DHASH_SHARDS],
}
const _: () = assert!(size_of::<DHashCtrl>() == 8448 && core::mem::offset_of!(DHashCtrl, shards) == 256);

impl DHashCtrl {
    /// # Safety
    /// `at` must point to memory for the table that no other process uses yet.
    pub(crate) unsafe fn init(at: *mut Self, tranche: c_int, key_size: u32, val_size: u32) {
        // SAFETY: the caller owns the memory, and zero bytes are valid for every field.
        unsafe {
            zero_slice(at.cast::<u8>(), size_of::<Self>());
            ((*at).tranche, (*at).key_size, (*at).val_size) = (tranche, key_size, val_size);
            AreaState::init(&raw mut (*at).area, tranche);
            for i in 0..SIFT_DHASH_SHARDS {
                ShmLock::init(&raw mut (*at).shards[i].0, tranche, |_| ());
            }
        }
    }
}

fn key_equal(a: &[u8], b: &[u8]) -> bool {
    match a.len() {
        8 => a[..8] == b[..8],
        12 => a[..12] == b[..12],
        32 => a[..32] == b[..32],
        _ => a == b,
    }
}

#[derive(Clone, Copy)]
struct DHashEntry<'a> {
    node: &'a DHashNode,
    start: *mut u8,
}

/// The nodes of a locked shard. It remembers the last segment of the area, where most nodes are.
struct Nodes<'a> {
    area: *mut PgDsaArea,
    layout: DHashLayout,
    segment: u64,
    base: *mut u8,
    shard: PhantomData<&'a DHashShard>,
}

impl<'a> Nodes<'a> {
    /// # Safety
    /// `pointer` must be allocated in the area.
    #[inline(always)]
    unsafe fn address(&mut self, pointer: u64) -> *mut u8 {
        const OFFSET_BITS: u32 = if cfg!(target_pointer_width = "64") { 40 } else { 27 };
        let (segment, offset) = (pointer >> OFFSET_BITS, (pointer & ((1 << OFFSET_BITS) - 1)) as usize);
        if segment != self.segment {
            // SAFETY: as the caller promises. The segment stays mapped while the allocation lives.
            self.base = unsafe { sift_shm_host_dsa_addr(self.area, pointer) }.wrapping_sub(offset);
            self.segment = segment;
        }
        self.base.wrapping_add(offset)
    }

    fn alloc(&self, bytes: usize) -> Option<u64> {
        // SAFETY: the area is attached.
        let pointer = unsafe { sift_shm_host_dsa_alloc_zero_nooom(self.area, bytes) };
        (pointer != INVALID_DSA_POINTER).then_some(pointer)
    }

    /// # Safety
    /// Nothing may point to the allocation any more.
    unsafe fn free(&mut self, pointer: u64) {
        self.segment = u64::MAX;
        // SAFETY: as the caller promises.
        unsafe { sift_shm_host_dsa_free(self.area, pointer) };
    }

    #[inline(always)]
    fn entry(&mut self, link: &Link) -> Option<DHashEntry<'a>> {
        let pointer = link.0.get();
        if pointer == INVALID_DSA_POINTER {
            return None;
        }
        // SAFETY: a link points to a node of this shard, which lives while it is linked or in use.
        let start = unsafe { self.address(pointer) };
        // SAFETY: as above.
        Some(DHashEntry { node: unsafe { &*start.cast() }, start })
    }

    fn key(&self, entry: &DHashEntry<'a>) -> &'a [u8] {
        // SAFETY: the key follows the node and does not change.
        unsafe { opt_slice(entry.start.wrapping_add(self.layout.key_off()), self.layout.key_size) }
    }

    fn value(&self, entry: &DHashEntry<'a>) -> *mut u8 {
        entry.start.wrapping_add(self.layout.val_off())
    }

    #[inline(always)]
    fn buckets(&mut self, shard: &DHashShard) -> &'a [Link] {
        if shard.buckets == INVALID_DSA_POINTER {
            return &[];
        }
        // SAFETY: a shard has as many buckets as it says.
        unsafe { opt_slice(self.address(shard.buckets).cast(), shard.nbuckets as usize) }
    }

    #[inline(always)]
    fn find(&mut self, shard: &DHashShard, key: &[u8], hash: u64) -> Option<(&'a Link, DHashEntry<'a>)> {
        let buckets = self.buckets(shard);
        if buckets.is_empty() {
            return None;
        }
        let mut link = &buckets[dhash_bucket_idx(hash, shard.nbuckets)];
        while let Some(entry) = self.entry(link) {
            if entry.node.hash == hash && key_equal(self.key(&entry), key) {
                return Some((link, entry));
            }
            link = &entry.node.next;
        }
        None
    }

    /// Makes room for one more entry. False when there are no buckets and no memory for them.
    fn grow(&mut self, shard: &mut DHashShard) -> bool {
        let old_at = shard.buckets;
        let Some(nbuckets) = dhash_next_nbuckets(old_at != INVALID_DSA_POINTER, shard.entries, shard.nbuckets) else {
            return true;
        };
        let Some(new_at) = self.alloc(nbuckets as usize * size_of::<Link>()) else {
            return old_at != INVALID_DSA_POINTER;
        };
        let old = self.buckets(shard);
        (shard.buckets, shard.nbuckets) = (new_at, nbuckets);
        let new = self.buckets(shard);
        for head in old {
            while let Some(DHashEntry { node, .. }) = self.entry(head) {
                head.0.set(node.next.0.get());
                node.next.0.set(new[dhash_bucket_idx(node.hash, nbuckets)].0.replace(node.at));
            }
        }
        if old_at != INVALID_DSA_POINTER {
            // SAFETY: the shard uses the new buckets.
            unsafe { self.free(old_at) };
        }
        true
    }

    /// Adds an entry with `refs` users, after `fill` made its value. `None` without memory for it.
    fn insert(
        &mut self,
        shard: &mut DHashShard,
        (key, hash, refs): (&[u8], u64, u32),
        fill: impl FnOnce(*mut u8),
    ) -> Option<DHashEntry<'a>> {
        let at = self.alloc(self.layout.node_bytes())?;
        // SAFETY: the new allocation has room for the node and the key, and nobody else knows it.
        let start = unsafe { self.address(at) };
        let node = DHashNode { at, next: Link(Cell::new(INVALID_DSA_POINTER)), hash, refs: AtomicU32::new(refs) };
        // SAFETY: as above.
        unsafe {
            start.cast::<DHashNode>().write(node);
            opt_slice_mut(start.wrapping_add(self.layout.key_off()), self.layout.key_size).copy_from_slice(key);
        }
        // SAFETY: the node was just written.
        let entry = DHashEntry { node: unsafe { &*start.cast() }, start };
        fill(self.value(&entry));
        let bucket = &self.buckets(shard)[dhash_bucket_idx(hash, shard.nbuckets)];
        entry.node.next.0.set(bucket.0.replace(at));
        shard.entries += 1;
        Some(entry)
    }

    /// Takes an entry out of the table. Its memory stays while a process has it pinned.
    fn unlink(&mut self, shard: &mut DHashShard, link: &Link, entry: &DHashEntry<'a>) {
        link.0.set(entry.node.next.0.replace(INVALID_DSA_POINTER));
        shard.entries -= 1;
        // SAFETY: the table gives up its own use of the node.
        unsafe { self.release(entry.node.at) };
    }

    /// # Safety
    /// The caller has a use of the node at `pointer` and gives it up.
    unsafe fn release(&mut self, pointer: u64) {
        // SAFETY: the node lives while it has a user, and nobody can reach it after the last one.
        unsafe {
            let refs = &raw const (*self.address(pointer).cast::<DHashNode>()).refs;
            if (*refs).fetch_sub(1, Ordering::AcqRel) == 1 {
                self.free(pointer);
            }
        }
    }

    /// Removes the first entry at or after the bucket of `hash`.
    fn evict(&mut self, shard: &mut DHashShard, hash: u64) {
        let buckets = self.buckets(shard);
        let (before, after) = buckets.split_at(dhash_bucket_idx(hash, shard.nbuckets));
        for link in after.iter().chain(before) {
            if let Some(entry) = self.entry(link) {
                return self.unlink(shard, link, &entry);
            }
        }
    }
}

/// A table that this process has attached. It stays mapped until the process ends.
#[derive(Clone, Copy, Debug)]
pub(crate) struct DHashTable {
    ctrl: &'static DHashCtrl,
    area: *mut PgDsaArea,
}

impl DHashTable {
    /// # Safety
    /// `local` must be null, or all zero, or filled by [`attach`](Self::attach).
    unsafe fn of(local: *const CDHashLocal) -> Option<Self> {
        // SAFETY: as the caller promises. The table of an attached area stays mapped.
        let (local, ctrl) = unsafe { (local.as_ref()?, (*local).ctrl.cast::<DHashCtrl>().as_ref()?) };
        (!local.area.is_null()).then_some(Self { ctrl, area: local.area.cast() })
    }

    /// Attaches the area of the table, and makes it when `create` is set. `None` when it cannot be used.
    ///
    /// # Safety
    /// `ctrl` must be null or a table that `init` made and that stays mapped. `local` must be all zero before
    /// the first call and must live until the process ends. `name` must be a C string of the program.
    pub(crate) unsafe fn attach(
        local: *mut CDHashLocal,
        ctrl: *mut DHashCtrl,
        create: bool,
        name: *const c_char,
    ) -> Result<Option<Self>, SiftError> {
        // SAFETY: as the caller promises.
        unsafe {
            if let (true, Some(table)) = ((*local).area.is_null(), ctrl.as_ref()) {
                let request = DsaAttachReq {
                    shared: (&raw const table.area).cast_mut().cast(),
                    tranche: table.tranche,
                    local: &raw mut (*local).area,
                    cx: (&raw mut (*local).area_cx).cast(),
                    registered: &raw mut (*local).exit_registered,
                    create,
                    keep: true,
                    ctx_name: name,
                    test_name: ptr::null(),
                    leave: detach_cb,
                    arg: local.expose_provenance(),
                };
                if !guard(|| pg::sift_crt_pg_attach_dsa((&raw const request).cast()))?.is_null() {
                    (*local).ctrl = ctrl.cast();
                }
            }
            Ok(Self::of(local))
        }
    }

    fn nodes<'a>(self) -> Nodes<'a> {
        let (key, value) = (self.ctrl.key_size as usize, self.ctrl.val_size as usize);
        let layout = DHashLayout::new(size_of::<DHashNode>(), key, value, MAXIMUM_ALIGNOF as usize);
        Nodes { area: self.area, layout, segment: u64::MAX, base: ptr::null_mut(), shard: PhantomData }
    }

    /// # Safety
    /// `key` must point to a key of this table.
    unsafe fn key<'k>(self, key: *const u8) -> &'k [u8] {
        // SAFETY: as the caller promises.
        unsafe { opt_slice(key, self.ctrl.key_size as usize) }
    }

    fn shard(self, hash: u64) -> &'static ShmLock<DHashShard> {
        &self.ctrl.shards[dhash_shard_idx(hash, SIFT_DHASH_SHARDS)]
    }

    /// Runs `work` with the shard of `hash` locked for changes.
    #[inline]
    fn change<T>(
        self,
        shard: &ShmLock<DHashShard>,
        work: impl for<'a> FnOnce(&mut Nodes<'a>, &mut DHashShard) -> T,
    ) -> Result<T, SiftError> {
        let mut held = shard.lock();
        let shard = &mut *held;
        Ok(guard(|| work(&mut self.nodes(), shard))?)
    }

    /// Lets `read` use the value of `key` while nobody changes the shard. False when there is none.
    #[inline]
    pub(crate) fn visit<T>(
        self,
        key: &[u8],
        hash: u64,
        read: impl FnOnce(*mut u8) -> T,
    ) -> Result<Option<T>, SiftError> {
        let held = self.shard(hash).read();
        let shard = &*held;
        Ok(guard(|| {
            let mut nodes = self.nodes();
            let (_, entry) = nodes.find(shard, key, hash)?;
            Some(read(nodes.value(&entry)))
        })?)
    }

    /// Lets `write` change the value of `key`; its second argument tells that the entry is new. `room` is the
    /// number of entries a shard may have, 0 for no limit, or `None` to add nothing. False when there is no entry.
    pub(crate) fn update(
        self,
        key: &[u8],
        hash: u64,
        room: Option<u32>,
        write: impl FnOnce(*mut u8, bool),
    ) -> Result<bool, SiftError> {
        self.change(self.shard(hash), |nodes, shard| {
            if let Some((_, entry)) = nodes.find(shard, key, hash) {
                write(nodes.value(&entry), false);
                return true;
            }
            let Some(room) = room else { return false };
            if !nodes.grow(shard) {
                return false;
            }
            if room > 0 && shard.entries >= room {
                nodes.evict(shard, hash);
            }
            nodes.insert(shard, (key, hash, 1), |value| write(value, true)).is_some()
        })
    }

    /// Removes `key`, after `last` has read its value. False when there is no entry.
    pub(crate) fn take(self, key: &[u8], hash: u64, last: impl FnOnce(*mut u8)) -> Result<bool, SiftError> {
        self.change(self.shard(hash), |nodes, shard| {
            let Some((link, entry)) = nodes.find(shard, key, hash) else { return false };
            last(nodes.value(&entry));
            nodes.unlink(shard, link, &entry);
            true
        })
    }

    /// Removes the entries whose key and value match, and returns how many.
    pub(crate) fn remove_if(self, mut matches: impl FnMut(*const u8, *mut u8) -> bool) -> Result<u32, SiftError> {
        let (mut removed, matches) = (0, &mut matches);
        for shard in &self.ctrl.shards {
            removed += self.change(shard, |nodes, shard| {
                let before = shard.entries;
                let buckets = if before > 0 { nodes.buckets(shard) } else { &[] };
                for mut link in buckets {
                    while let Some(entry) = nodes.entry(link) {
                        if matches(nodes.key(&entry).as_ptr(), nodes.value(&entry)) {
                            nodes.unlink(shard, link, &entry);
                        } else {
                            link = &entry.node.next;
                        }
                    }
                }
                before - shard.entries
            })?;
        }
        Ok(removed)
    }

    /// Keeps the memory of the entry of `key` until [`unpin`](Self::unpin). `fill` makes the value of a new one.
    fn pin(self, key: &[u8], hash: u64, fill: impl FnOnce(*mut u8)) -> Result<Option<CDHashPin>, SiftError> {
        let pin = |nodes: &Nodes<'_>, entry: &DHashEntry<'_>| CDHashPin {
            node_dp: entry.node.at,
            val: entry.start.wrapping_add(nodes.layout.val_off()).cast(),
        };
        let use_again = |nodes: &mut Nodes<'_>, shard: &DHashShard| {
            let (_, entry) = nodes.find(shard, key, hash)?;
            entry.node.refs.fetch_add(1, Ordering::Relaxed);
            Some(pin(nodes, &entry))
        };
        {
            let held = self.shard(hash).read();
            let shard = &*held;
            if let Some(found) = guard(|| use_again(&mut self.nodes(), shard))? {
                return Ok(Some(found));
            }
        }
        self.change(self.shard(hash), |nodes, shard| {
            if let Some(found) = use_again(nodes, shard) {
                return Some(found);
            }
            let entry = if nodes.grow(shard) { nodes.insert(shard, (key, hash, 2), fill) } else { None }?;
            Some(pin(nodes, &entry))
        })
    }

    /// # Safety
    /// `pointer` must come from a [`pin`](Self::pin) that was not given back yet.
    unsafe fn unpin(self, pointer: u64) -> Result<(), SiftError> {
        // SAFETY: as the caller promises.
        Ok(guard(|| unsafe { self.nodes().release(pointer) })?)
    }
}

/// Leaves the area at the end of the process. The entries stay for the others.
unsafe extern "C" fn detach_cb(_code: c_int, local: usize) {
    let local = ptr::with_exposed_provenance_mut::<CDHashLocal>(local);
    // SAFETY: `attach` registered this state, which lives as long as the process, and nothing uses it any more.
    unsafe {
        let Some(table) = DHashTable::of(local) else { return };
        let mut state = table.ctrl.area.lock();
        state.users = state.users.saturating_sub(1);
        sift_shm_host_dsa_detach(table.area);
        (*local).area = ptr::null_mut();
        let context = core::mem::replace(&mut (*local).area_cx, ptr::null_mut());
        if !context.is_null() {
            sift_shm_host_mcxt_delete(context);
        }
    }
}

/// Runs `work` for a caller that gets PostgreSQL errors as jumps.
///
/// # Safety
/// No frame between the caller and the guard of PostgreSQL may need a destructor.
unsafe fn raised<T>(none: T, work: impl FnOnce() -> Result<Option<T>, SiftError>) -> T {
    // SAFETY: as the caller promises. `work` has let go of its lock when it returns the error.
    unsafe {
        pg_global::result_out(none, |out| {
            if let Some(value) = work()? {
                *out = value;
            }
            Ok(())
        })
    }
}

/// # Safety
/// `ctrl` must point to memory for the table that no other process uses yet.
pub unsafe extern "C" fn sift_shm_dhash_ctrl_init(
    ctrl: *mut sift_abi::handles::SiftShmDHashCtrl,
    tranche: c_int,
    key_size: u32,
    val_size: u32,
) {
    // SAFETY: as the caller promises.
    unsafe { DHashCtrl::init(ctrl.cast(), tranche, key_size, val_size) };
}

/// # Safety
/// As [`DHashTable::attach`].
pub unsafe extern "C" fn sift_shm_dhash_attach(
    loc: *mut sift_abi::handles::SiftShmDHashLocal,
    ctrl: *mut sift_abi::handles::SiftShmDHashCtrl,
    create: bool,
    ctx_name: *const c_char,
) -> bool {
    // SAFETY: as the caller promises.
    unsafe { raised(false, || Ok(DHashTable::attach(loc.cast(), ctrl.cast(), create, ctx_name)?.map(|_| true))) }
}

/// # Safety
/// `loc` must be the state of a table that was attached or not yet, `key` a key of it, and `out_val` must have
/// room for a value.
pub unsafe fn sift_shm_dhash_lookup_copy(
    loc: *mut CDHashLocal,
    key: *const u8,
    hash: u64,
    out_val: *mut c_void,
) -> bool {
    // SAFETY: as the caller promises.
    unsafe {
        let Some(table) = DHashTable::of(loc) else { return false };
        let copy = |value: *mut u8| value.copy_to_nonoverlapping(out_val.cast(), table.ctrl.val_size as usize);
        raised(false, || Ok(table.visit(table.key(key), hash, copy)?.map(|()| true)))
    }
}

/// # Safety
/// As [`sift_shm_dhash_lookup_copy`]; `visit_fn` must accept a value and `arg`.
pub unsafe fn sift_shm_dhash_visit(
    loc: *mut CDHashLocal,
    key: *const u8,
    hash: u64,
    visit_fn: VisitFn,
    arg: *mut c_void,
) -> bool {
    // SAFETY: as the caller promises.
    unsafe {
        let (Some(table), Some(visit)) = (DHashTable::of(loc), visit_fn) else { return false };
        raised(false, || Ok(table.visit(table.key(key), hash, |value| visit(value.cast(), arg))?.map(|()| true)))
    }
}

/// # Safety
/// As [`sift_shm_dhash_lookup_copy`]; `mutate_fn` must accept a value and `arg`, and a new value is all zero.
unsafe fn update(
    loc: *mut CDHashLocal,
    (key, hash, room): (*const u8, u64, Option<u32>),
    mutate_fn: MutateFn,
    arg: *mut c_void,
) -> bool {
    // SAFETY: as the caller promises.
    unsafe {
        let (Some(table), Some(mutate)) = (DHashTable::of(loc), mutate_fn) else { return false };
        let write = |value: *mut u8, created| mutate(value.cast(), created, arg);
        raised(false, || table.update(table.key(key), hash, room, write).map(Some))
    }
}

/// # Safety
/// As [`update`].
pub unsafe fn sift_shm_dhash_mutate(
    loc: *mut CDHashLocal,
    key: *const u8,
    hash: u64,
    insert_if_missing: bool,
    mutate_fn: MutateFn,
    arg: *mut c_void,
) -> bool {
    // SAFETY: as the caller promises.
    unsafe { update(loc, (key, hash, insert_if_missing.then_some(0)), mutate_fn, arg) }
}

/// # Safety
/// As [`update`].
pub unsafe fn sift_shm_dhash_insert_capped(
    loc: *mut CDHashLocal,
    key: *const u8,
    hash: u64,
    shard_cap: u32,
    mutate_fn: MutateFn,
    arg: *mut c_void,
) -> bool {
    // SAFETY: as the caller promises.
    unsafe { update(loc, (key, hash, Some(shard_cap)), mutate_fn, arg) }
}

/// # Safety
/// As [`sift_shm_dhash_lookup_copy`].
pub unsafe fn sift_shm_dhash_delete(loc: *mut CDHashLocal, key: *const u8, hash: u64) -> bool {
    // SAFETY: as the caller promises.
    unsafe {
        let Some(table) = DHashTable::of(loc) else { return false };
        raised(false, || table.take(table.key(key), hash, |_| ()).map(Some))
    }
}

/// # Safety
/// As [`sift_shm_dhash_lookup_copy`]; `match_fn` must accept a key, a value and `arg`.
pub unsafe fn sift_shm_dhash_delete_if(loc: *mut CDHashLocal, match_fn: MatchFn, arg: *mut c_void) -> u64 {
    // SAFETY: as the caller promises.
    unsafe {
        let Some(table) = DHashTable::of(loc) else { return 0 };
        let matches = |key: *const u8, value: *mut u8| match_fn(key.cast(), value.cast_const().cast(), arg);
        u64::from(raised(0, || table.remove_if(matches).map(Some)))
    }
}

/// # Safety
/// As [`sift_shm_dhash_lookup_copy`]; `init_fn` must accept an all-zero value and `init_arg`.
pub unsafe fn sift_shm_dhash_pin_or_insert(
    loc: *mut CDHashLocal,
    key: *const u8,
    hash: u64,
    init_fn: InitValFn,
    init_arg: *mut c_void,
    pin: *mut CDHashPin,
) -> bool {
    // SAFETY: as the caller promises.
    unsafe {
        let (Some(table), Some(init)) = (DHashTable::of(loc), init_fn) else { return false };
        let fill = |value: *mut u8| init(value.cast(), init_arg);
        let found = raised(None, || table.pin(table.key(key), hash, fill).map(Some));
        found.is_some_and(|found| {
            pin.write(found);
            true
        })
    }
}

/// # Safety
/// `loc` must be the state of the table, and `pin` filled by [`sift_shm_dhash_pin_or_insert`].
pub unsafe fn sift_shm_dhash_unpin(loc: *mut CDHashLocal, pin: *mut CDHashPin) {
    // SAFETY: as the caller promises.
    unsafe {
        if let Some(table) = DHashTable::of(loc) {
            raised((), || table.unpin((*pin).node_dp).map(Some));
        }
    }
}
