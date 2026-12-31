use core::cell::RefCell;
use core::ffi::c_void;
use sift_shm::RelFileLocator;
use std::collections::{HashMap, VecDeque};
#[inline]
fn score_order(score: f32) -> u32 {
    let mut bits = score.to_bits();
    bits = if (bits & 0x8000_0000) != 0 { !bits } else { bits | 0x8000_0000 };
    !bits
}
#[inline]
fn order_to_score(order: u32) -> f32 {
    let inverted = !order;
    let bits = if (inverted & 0x8000_0000) != 0 { inverted & 0x7FFF_FFFF } else { !inverted };
    f32::from_bits(bits)
}
pub const HIT_BYTES: usize = 20;
/// A hit as bytes that sort by falling score, then by key.
pub fn hit_to_bytes(key: u64, root: u64, score: f32) -> [u8; HIT_BYTES] {
    let mut raw = [0; HIT_BYTES];
    raw[..4].copy_from_slice(&score_order(score).to_be_bytes());
    raw[4..12].copy_from_slice(&key.to_be_bytes());
    raw[12..].copy_from_slice(&root.to_be_bytes());
    raw
}
/// The key, the root and the score of a hit.
pub fn hit_from_bytes(raw: &[u8; HIT_BYTES]) -> (u64, u64, f32) {
    let number = |bytes: &[u8]| bytes.iter().fold(0, |sum, &byte| sum << 8 | u64::from(byte));
    (number(&raw[4..12]), number(&raw[12..]), order_to_score(number(&raw[..4]) as u32))
}
const SEMI_ENTRIES: usize = 16;
/// Which keys of which table a set holds, for one state of the table.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SemiKey {
    pub dim: u32,
    pub attno: i16,
    pub quals: Box<[u8]>,
    pub xmax: u64,
}
impl SemiKey {
    pub fn new(dim: u32, attno: i16, quals: &[u8], xmax: u64) -> Self {
        Self { dim, attno, quals: quals.into(), xmax }
    }
}
/// A kept set of keys. What it points to lives in `cx`.
#[derive(Clone, Debug)]
pub struct SemiSlot {
    pub key: SemiKey,
    pub cx: *mut sift_abi::HostMemCtx,
    pub vis: *mut c_void,
    pub set: *const [i64],
    pub used: u64,
}
sift_pg_base::pg_backend_local! {
    static SEMI_ENTS: RefCell<[Option<SemiSlot>; SEMI_ENTRIES]> = const { RefCell::new([const { None }; SEMI_ENTRIES]) };
}
pub fn sift_rs_semi_oldest() -> u64 {
    SEMI_ENTS.with(|slots| slots.borrow().iter().flatten().map(|slot| slot.used).min().unwrap_or(u64::MAX))
}
/// Forgets the set that was not used for the longest time. The caller deletes the context.
pub fn sift_rs_semi_evict_one() -> Option<*mut sift_abi::HostMemCtx> {
    SEMI_ENTS.with(|slots| {
        let mut slots = slots.borrow_mut();
        let oldest =
            slots.iter_mut().filter(|slot| slot.is_some()).min_by_key(|slot| slot.as_ref().map(|slot| slot.used))?;
        oldest.take().map(|slot| slot.cx)
    })
}
/// The set of `key` if `sees_same` holds for its `vis`. A `tick` marks it as used then.
pub fn sift_rs_semi_find(
    key: &SemiKey,
    tick: Option<u64>,
    sees_same: impl Fn(*const c_void) -> bool,
) -> Option<*const [i64]> {
    SEMI_ENTS.with(|slots| {
        let mut slots = slots.borrow_mut();
        let slot = slots.iter_mut().flatten().find(|slot| slot.key == *key && sees_same(slot.vis))?;
        slot.used = tick.unwrap_or(slot.used);
        Some(slot.set)
    })
}
/// The place of the new set, or the set again when all places are taken.
pub fn sift_rs_semi_insert(slot: SemiSlot) -> Result<usize, SemiSlot> {
    SEMI_ENTS.with(|slots| {
        let mut slots = slots.borrow_mut();
        let Some(at) = slots.iter().position(Option::is_none) else { return Err(slot) };
        slots[at] = Some(slot);
        Ok(at)
    })
}
pub fn sift_rs_semi_clear_slot(at: usize) {
    SEMI_ENTS.with(|slots| slots.borrow_mut()[at] = None);
}
/// Which bytes of which file an object holds.
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub struct SegKey {
    pub file: RelFileLocator,
    pub generation: u64,
    pub id: u64,
    pub size: usize,
    pub kind: i32,
}
struct SegEnt {
    key: SegKey,
    obj: *mut c_void,
    pins: i32,
    ready: bool,
    stale: bool,
    used: u64,
}
#[derive(Default)]
struct SegCacheState {
    last_id: u64,
    bytes: usize,
    by_id: HashMap<u64, SegEnt>,
    by_key: HashMap<SegKey, u64>,
    lru: VecDeque<u64>,
}
impl SegCacheState {
    fn remove_lru(&mut self, id: u64) {
        if let Some(at) = self.lru.iter().position(|&other| other == id) {
            self.lru.remove(at);
        }
    }
    fn drop_ent(&mut self, id: u64) -> Option<*mut c_void> {
        self.remove_lru(id);
        let ent = self.by_id.remove(&id)?;
        if !ent.stale {
            self.by_key.remove(&ent.key);
        }
        self.bytes = self.bytes.saturating_sub(ent.key.size);
        Some(ent.obj)
    }
}
sift_pg_base::pg_backend_local! {
    static SEG_CACHE: RefCell<SegCacheState> = RefCell::default();
}
/// An object that stays in the cache until it is unpinned.
#[derive(Copy, Clone, Debug)]
pub struct Pinned {
    /// Never 0.
    pub handle: u64,
    pub obj: *mut c_void,
    pub ready: bool,
}
pub fn sift_rs_segcache_lookup_pin(key: &SegKey, tick: u64) -> Option<Pinned> {
    SEG_CACHE.with(|cache| {
        let cache = &mut *cache.borrow_mut();
        let handle = *cache.by_key.get(key)?;
        let ent = cache.by_id.get_mut(&handle)?;
        ent.used = tick;
        ent.pins += 1;
        let (pinned, was_free) = (Pinned { handle, obj: ent.obj, ready: ent.ready }, ent.pins == 1);
        if was_free {
            cache.remove_lru(handle);
        }
        Some(pinned)
    })
}
pub fn sift_rs_segcache_insert_pin(key: SegKey, obj: *mut c_void, tick: u64) -> Pinned {
    SEG_CACHE.with(|cache| {
        let mut cache = cache.borrow_mut();
        cache.last_id += 1;
        let handle = cache.last_id;
        cache.bytes = cache.bytes.saturating_add(key.size);
        cache.by_key.insert(key, handle);
        cache.by_id.insert(handle, SegEnt { key, obj, pins: 1, ready: false, stale: false, used: tick });
        Pinned { handle, obj, ready: false }
    })
}
pub fn sift_rs_segcache_ready(handle: u64) {
    SEG_CACHE.with(|cache| {
        if let Some(ent) = cache.borrow_mut().by_id.get_mut(&handle) {
            ent.ready = true;
        }
    });
}
/// The object if the cache does not keep it. The caller frees it.
pub fn sift_rs_segcache_unpin(handle: u64, tick: u64) -> Option<*mut c_void> {
    SEG_CACHE.with(|cache| {
        let mut cache = cache.borrow_mut();
        let ent = cache.by_id.get_mut(&handle)?;
        ent.pins -= 1;
        if ent.pins > 0 {
            return None;
        }
        if ent.stale || !ent.ready {
            return cache.drop_ent(handle);
        }
        ent.used = tick;
        cache.lru.push_back(handle);
        None
    })
}
pub fn sift_rs_segcache_abort_new(handle: u64) -> Option<*mut c_void> {
    SEG_CACHE.with(|cache| cache.borrow_mut().drop_ent(handle))
}
pub fn sift_rs_segcache_oldest() -> u64 {
    SEG_CACHE.with(|cache| {
        let cache = cache.borrow();
        cache.lru.front().and_then(|id| cache.by_id.get(id)).map_or(u64::MAX, |ent| ent.used)
    })
}
/// Removes the object that nobody used for the longest time. The caller frees it.
pub fn sift_rs_segcache_evict_one() -> Option<*mut c_void> {
    SEG_CACHE.with(|cache| {
        let mut cache = cache.borrow_mut();
        let oldest = *cache.lru.front()?;
        cache.drop_ent(oldest)
    })
}
pub fn sift_rs_segcache_has(key: &SegKey) -> bool {
    SEG_CACHE.with(|cache| {
        let cache = cache.borrow();
        cache.by_key.get(key).and_then(|id| cache.by_id.get(id)).is_some_and(|ent| ent.ready)
    })
}
/// Forgets a file. The caller frees the objects; those still in use come out of their last unpin.
pub fn sift_rs_segcache_drop_file(file: RelFileLocator) -> Vec<*mut c_void> {
    SEG_CACHE.with(|cache| {
        let cache = &mut *cache.borrow_mut();
        let mut unused = Vec::new();
        for (&id, ent) in cache.by_id.iter_mut().filter(|(_, ent)| !ent.stale && ent.key.file == file) {
            if ent.pins > 0 {
                ent.stale = true;
                cache.by_key.remove(&ent.key);
            } else {
                unused.push(id);
            }
        }
        unused.into_iter().filter_map(|id| cache.drop_ent(id)).collect()
    })
}
pub fn sift_rs_segcache_bytes() -> usize {
    SEG_CACHE.with(|cache| cache.borrow().bytes)
}
