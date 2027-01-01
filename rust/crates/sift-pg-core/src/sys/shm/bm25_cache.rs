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
#[derive(Debug)]
pub struct SemiSlot<T> {
    pub key: SemiKey,
    pub value: T,
    pub used: u64,
}
#[derive(Debug)]
pub struct SemiCache<T>([Option<SemiSlot<T>>; SEMI_ENTRIES]);
impl<T> Default for SemiCache<T> {
    fn default() -> Self {
        Self([const { None }; SEMI_ENTRIES])
    }
}
impl<T> SemiCache<T> {
    pub fn oldest(&self) -> u64 {
        self.0.iter().flatten().map(|slot| slot.used).min().unwrap_or(u64::MAX)
    }
    pub fn evict_one(&mut self) -> Option<T> {
        self.0
            .iter_mut()
            .filter(|slot| slot.is_some())
            .min_by_key(|slot| slot.as_ref().map(|s| s.used))?
            .take()
            .map(|slot| slot.value)
    }
    pub fn find(&mut self, key: &SemiKey, tick: Option<u64>, sees_same: impl Fn(&T) -> bool) -> Option<&T> {
        let slot = self.0.iter_mut().flatten().find(|slot| slot.key == *key && sees_same(&slot.value))?;
        if let Some(used) = tick {
            slot.used = used;
        }
        Some(&slot.value)
    }
    pub fn insert(&mut self, slot: SemiSlot<T>) -> Result<usize, SemiSlot<T>> {
        let Some(at) = self.0.iter().position(Option::is_none) else {
            return Err(slot);
        };
        self.0[at] = Some(slot);
        Ok(at)
    }
    pub fn clear_slot(&mut self, at: usize) {
        self.0[at] = None;
    }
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
#[derive(Debug)]
struct SegEnt<T> {
    key: SegKey,
    obj: T,
    pins: i32,
    ready: bool,
    stale: bool,
    used: u64,
}
#[derive(Debug)]
pub struct SegCacheState<T> {
    last_id: u64,
    bytes: usize,
    by_id: HashMap<u64, SegEnt<T>>,
    by_key: HashMap<SegKey, u64>,
    lru: VecDeque<u64>,
}
impl<T> Default for SegCacheState<T> {
    fn default() -> Self {
        Self { last_id: 0, bytes: 0, by_id: HashMap::new(), by_key: HashMap::new(), lru: VecDeque::new() }
    }
}
impl<T> SegCacheState<T> {
    fn remove_lru(&mut self, id: u64) {
        if let Some(at) = self.lru.iter().position(|&other| other == id) {
            self.lru.remove(at);
        }
    }
    fn drop_ent(&mut self, id: u64) -> Option<T> {
        self.remove_lru(id);
        let ent = self.by_id.remove(&id)?;
        if !ent.stale {
            self.by_key.remove(&ent.key);
        }
        self.bytes = self.bytes.saturating_sub(ent.key.size);
        Some(ent.obj)
    }
}
/// An object that stays in the cache until it is unpinned.
#[derive(Copy, Clone, Debug)]
pub struct Pinned {
    /// Never 0.
    pub handle: u64,
    pub ready: bool,
}
impl<T> SegCacheState<T> {
    pub fn object(&self, pin: Pinned) -> Option<&T> {
        self.by_id.get(&pin.handle).filter(|e| e.pins > 0).map(|e| &e.obj)
    }
    pub fn lookup_pin(&mut self, key: &SegKey, tick: u64) -> Option<Pinned> {
        let handle = *self.by_key.get(key)?;
        let ent = self.by_id.get_mut(&handle)?;
        ent.used = tick;
        ent.pins += 1;
        let (pinned, was_free) = (Pinned { handle, ready: ent.ready }, ent.pins == 1);
        if was_free {
            self.remove_lru(handle);
        }
        Some(pinned)
    }
    pub fn insert_pin(&mut self, key: SegKey, obj: T, tick: u64) -> Pinned {
        self.last_id += 1;
        let handle = self.last_id;
        self.bytes = self.bytes.saturating_add(key.size);
        self.by_key.insert(key, handle);
        self.by_id.insert(handle, SegEnt { key, obj, pins: 1, ready: false, stale: false, used: tick });
        Pinned { handle, ready: false }
    }
    pub fn ready(&mut self, handle: u64) {
        if let Some(ent) = self.by_id.get_mut(&handle) {
            ent.ready = true;
        }
    }
    /// The object if the cache does not keep it. The caller frees it.
    pub fn unpin(&mut self, handle: u64, tick: u64) -> Option<T> {
        let ent = self.by_id.get_mut(&handle)?;
        ent.pins -= 1;
        if ent.pins > 0 {
            return None;
        }
        if ent.stale || !ent.ready {
            return self.drop_ent(handle);
        }
        ent.used = tick;
        self.lru.push_back(handle);
        None
    }
    pub fn abort_new(&mut self, handle: u64) -> Option<T> {
        self.drop_ent(handle)
    }
    pub fn oldest(&self) -> u64 {
        self.lru.front().and_then(|id| self.by_id.get(id)).map_or(u64::MAX, |ent| ent.used)
    }
    /// Removes the object that nobody used for the longest time. The caller frees it.
    pub fn evict_one(&mut self) -> Option<T> {
        let oldest = *self.lru.front()?;
        self.drop_ent(oldest)
    }
    pub fn has(&self, key: &SegKey) -> bool {
        self.by_key.get(key).and_then(|id| self.by_id.get(id)).is_some_and(|ent| ent.ready)
    }
    /// Forgets a file. The caller frees the objects; those still in use come out of their last unpin.
    pub fn drop_file(&mut self, file: RelFileLocator) -> Vec<T> {
        let mut unused = Vec::new();
        for (&id, ent) in self.by_id.iter_mut().filter(|(_, ent)| !ent.stale && ent.key.file == file) {
            if ent.pins > 0 {
                ent.stale = true;
                self.by_key.remove(&ent.key);
            } else {
                unused.push(id);
            }
        }
        unused.into_iter().filter_map(|id| self.drop_ent(id)).collect()
    }
    pub fn bytes(&self) -> usize {
        self.bytes
    }
}
