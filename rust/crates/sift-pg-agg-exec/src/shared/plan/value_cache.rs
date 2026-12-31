//! Results of an expression of one input, kept by input value for the life of a scan.
use core::mem::size_of;
use core::ptr;
use sift_abi::HostMemCtx;
use sift_agg_vexpr::ext::{murmurhash64, val_cache_must_freeze, val_cache_should_disable};
use sift_agg_vexpr::{VAL_CACHE_INIT_CAP, VAL_CACHE_MAX_BYTES, VAL_CACHE_MAX_CAP, VAL_CACHE_MAX_ENTRIES};
use sift_host::SiftError;
use sift_pg_base::c::{sift_host_free, sift_host_hash_bytes_ext};
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_pg_base::pg::{McxtOps, McxtRef};

#[derive(Copy, Clone, Debug)]
pub enum ValueKey<'a> {
    Int(i64),
    Text(&'a [u8]),
}
impl ValueKey<'_> {
    fn hash(&self) -> u64 {
        match self {
            Self::Int(v) => murmurhash64(*v as u64) | 1,
            // SAFETY: the pointer and the length come from one slice.
            Self::Text(b) => unsafe { sift_host_hash_bytes_ext(b.as_ptr(), b.len(), 0) | 1 },
        }
    }
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
struct CacheSlot {
    hash: u64,
    ikey: i64,
    text: *const u8,
    text_len: u32,
    isnull: bool,
    val: u64,
}
sift_pg_base::from_zeros!(CacheSlot);
impl CacheSlot {
    fn holds(&self, hash: u64, key: &ValueKey<'_>) -> bool {
        self.hash == hash
            && match key {
                ValueKey::Int(v) => self.ikey == *v,
                // SAFETY: `reserve` stored `text_len` bytes at `text`, in the context of the cache.
                ValueKey::Text(b) => unsafe { opt_slice(self.text, self.text_len as usize) == *b },
            }
    }
}

/// A key that `reserve` has made room for, to be passed to `insert`.
#[derive(Debug)]
pub struct ReservedKey {
    slot: CacheSlot,
    bytes: usize,
}

#[repr(C)]
#[derive(Debug)]
pub struct ValueCache {
    cx: McxtRef<'static>,
    slots: *mut CacheSlot,
    cap: u32,
    entries: u32,
    mem_bytes: usize,
    probes: u32,
    hits: u32,
    text: bool,
    null_known: bool,
    null_isnull: bool,
    null_val: u64,
    frozen: bool,
    disabled: bool,
}
impl ValueCache {
    /// # Safety
    /// `cx` is a live memory context used by this cache alone, and the cache is not used after its reset or deletion.
    pub unsafe fn new(cx: *mut HostMemCtx, text: bool) -> Result<Self, SiftError> {
        // SAFETY: the caller keeps the context alive for as long as the cache is used.
        let cx: McxtRef<'static> = unsafe { McxtRef::from_raw(cx) };
        let slots = cx.zeroed_slice(VAL_CACHE_INIT_CAP)?;
        Ok(Self {
            cx,
            slots: slots.leak().as_mut_ptr(),
            cap: VAL_CACHE_INIT_CAP as u32,
            entries: 0,
            mem_bytes: VAL_CACHE_INIT_CAP * size_of::<CacheSlot>(),
            probes: 0,
            hits: 0,
            text,
            null_known: false,
            null_isnull: false,
            null_val: 0,
            frozen: false,
            disabled: false,
        })
    }
    fn slots(&self) -> &[CacheSlot] {
        // SAFETY: `slots` holds `cap` zeroed or written slots in the live context of the cache.
        unsafe { opt_slice(self.slots, self.cap as usize) }
    }
    fn slots_mut(&mut self) -> &mut [CacheSlot] {
        // SAFETY: as in `slots`, and `&mut self` is the only access to them.
        unsafe { opt_slice_mut(self.slots, self.cap as usize) }
    }
    pub fn context(&self) -> *mut HostMemCtx {
        self.cx.as_ptr()
    }
    pub fn is_text(&self) -> bool {
        self.text
    }
    pub fn is_disabled(&self) -> bool {
        self.disabled
    }
    pub fn null_result(&self) -> Option<(u64, bool)> {
        self.null_known.then_some((self.null_val, self.null_isnull))
    }
    pub fn set_null_result(&mut self, val: u64, isnull: bool, bytes: usize) {
        (self.null_known, self.null_val, self.null_isnull) = (true, val, isnull);
        self.mem_bytes += bytes;
    }
    pub fn find(&mut self, key: &ValueKey<'_>) -> Option<(u64, bool)> {
        self.probes += 1;
        let hash = key.hash();
        let slots = self.slots();
        let mask = slots.len() - 1;
        let mut idx = (hash as usize) & mask;
        while slots[idx].hash != 0 {
            if slots[idx].holds(hash, key) {
                let hit = (slots[idx].val, slots[idx].isnull);
                self.hits += 1;
                return Some(hit);
            }
            idx = (idx + 1) & mask;
        }
        None
    }
    /// Makes room for `key` after a miss, or returns `None` when the cache takes no more keys.
    pub fn reserve(&mut self, key: &ValueKey<'_>) -> Result<Option<ReservedKey>, SiftError> {
        if self.frozen {
            self.disabled |= val_cache_should_disable(self.probes, self.hits);
            return Ok(None);
        }
        if val_cache_must_freeze(self.entries, self.mem_bytes, self.cap, size_of::<CacheSlot>()) {
            self.frozen = true;
            return Ok(None);
        }
        if (self.entries + 1) * 2 > self.cap && (self.cap as usize) < VAL_CACHE_MAX_CAP {
            self.grow()?;
        }
        let mut slot = CacheSlot { hash: key.hash(), ikey: 0, text: ptr::null(), text_len: 0, isnull: false, val: 0 };
        let mut bytes = 0;
        match key {
            ValueKey::Int(v) => slot.ikey = *v,
            ValueKey::Text(b) => {
                slot.text = self.cx.copy_slice(b)?.leak().as_ptr();
                slot.text_len = b.len() as u32;
                bytes = b.len() + 1;
            }
        }
        Ok(Some(ReservedKey { slot, bytes }))
    }
    pub fn insert(&mut self, key: ReservedKey, val: u64, isnull: bool, bytes: usize) {
        Self::place(self.slots_mut(), CacheSlot { val, isnull, ..key.slot });
        self.entries += 1;
        self.mem_bytes += key.bytes + bytes;
        self.frozen = (self.entries as usize) >= VAL_CACHE_MAX_ENTRIES || self.mem_bytes >= VAL_CACHE_MAX_BYTES;
    }
    fn place(slots: &mut [CacheSlot], slot: CacheSlot) {
        let mask = slots.len() - 1;
        let mut idx = (slot.hash as usize) & mask;
        while slots[idx].hash != 0 {
            idx = (idx + 1) & mask;
        }
        slots[idx] = slot;
    }
    fn grow(&mut self) -> Result<(), SiftError> {
        let old_cap = self.cap as usize;
        let grown = self.cx.zeroed_slice(old_cap * 2)?.leak();
        for slot in self.slots().iter().filter(|s| s.hash != 0) {
            Self::place(grown, *slot);
        }
        // SAFETY: the old table came from the same context and is not used again.
        unsafe { sift_host_free(self.slots) };
        self.slots = grown.as_mut_ptr();
        self.cap *= 2;
        self.mem_bytes += old_cap * size_of::<CacheSlot>();
        Ok(())
    }
}
