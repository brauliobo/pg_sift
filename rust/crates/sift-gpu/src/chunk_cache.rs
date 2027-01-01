//! Which chunks the memory of the device holds, and where. It is cut into slabs that are filled one after another and
//! emptied as a whole.
use crate::vk_consts::{SIFT_VK_CACHE_MIN, SIFT_VK_VRAM_FIXED, SLAB_BYTES, SLAB_WORDS};
use crate::vk_types::SiftVkKey;
use core::hash::{BuildHasherDefault, Hasher};
use std::collections::HashMap;

/// The descriptor of a chunk that the kernels read.
pub type Descriptor = [u32; 8];
const CHUNKS_PER_SLAB: usize = 1536;
const CHUNKS_MIN: usize = 3072;

/// Mixes the words of a key.
#[derive(Clone, Copy, Debug, Default)]
pub struct KeyHasher(u64);
impl Hasher for KeyHasher {
    fn finish(&self) -> u64 {
        self.0
    }
    fn write(&mut self, bytes: &[u8]) {
        bytes.iter().for_each(|&byte| self.write_u64(u64::from(byte)));
    }
    fn write_u32(&mut self, word: u32) {
        self.write_u64(u64::from(word));
    }
    fn write_u64(&mut self, word: u64) {
        let mixed = (self.0.rotate_left(26) ^ word).wrapping_mul(0xff51_afd7_ed55_8ccd);
        self.0 = mixed ^ (mixed >> 33);
    }
}
#[derive(Clone, Copy, Debug)]
struct Entry {
    slab: usize,
    descriptor: Descriptor,
}
#[derive(Clone, Debug, Default)]
struct Slab {
    used: u32,
    keys: Vec<SiftVkKey>,
    /// When it was used last, and by which batch.
    stamp: u64,
    batch: u64,
    /// How often it was emptied.
    generation: u64,
    held: bool,
}
#[derive(Debug, Default)]
pub struct ChunkCache {
    slabs: Vec<Slab>,
    entries: HashMap<SiftVkKey, Entry, BuildHasherDefault<KeyHasher>>,
    /// The slab that the last chunk went to.
    filling: usize,
    clock: u64,
    batch: u64,
    done: u64,
    evictions: u64,
}
/// The slabs of a cache of `bytes` when one buffer holds `max_buffer` and the device lends `envelope`.
pub fn slabs_for(max_buffer: u32, envelope: u64, bytes: u64) -> u32 {
    let limit = u64::from(max_buffer).min((4 << 30) - SLAB_BYTES);
    let room = if envelope > SIFT_VK_VRAM_FIXED { envelope - SIFT_VK_VRAM_FIXED } else { SIFT_VK_CACHE_MIN };
    (bytes.min(limit).min(room) / SLAB_BYTES) as u32
}
impl ChunkCache {
    pub fn new(slabs: u32) -> Self {
        Self { slabs: vec![Slab::default(); slabs as usize], ..Self::default() }
    }
    pub fn slabs(&self) -> u32 {
        self.slabs.len() as u32
    }
    pub fn host_bytes(&self) -> u64 {
        let keys: usize = self.slabs.iter().map(|slab| slab.keys.capacity()).sum();
        let entries = self.entries.capacity() * (size_of::<(SiftVkKey, Entry)>() + 1);
        (entries + keys * size_of::<SiftVkKey>() + self.slabs.capacity() * size_of::<Slab>()) as u64
    }
    pub fn evictions(&self) -> u64 {
        self.evictions
    }
    pub fn find(&self, key: &SiftVkKey) -> Option<&Descriptor> {
        self.entries.get(key).map(|entry| &entry.descriptor)
    }
    /// The descriptor of a chunk that the running batch reads: it stays until that is done.
    pub fn read(&mut self, key: &SiftVkKey) -> Option<Descriptor> {
        let entry = *self.entries.get(key)?;
        self.touch(entry.slab);
        Some(entry.descriptor)
    }
    pub fn touch(&mut self, slab: usize) {
        self.clock += 1;
        (self.slabs[slab].stamp, self.slabs[slab].batch) = (self.clock, self.batch);
    }
    /// Makes room for a chunk of `words` and keeps what `describe` says of the place; `None` when every slab is in use.
    pub fn insert(
        &mut self,
        key: &SiftVkKey,
        words: u32,
        describe: impl FnOnce(u32) -> Descriptor,
    ) -> Option<Descriptor> {
        while self.entries.len() >= (self.slabs.len() * CHUNKS_PER_SLAB).max(CHUNKS_MIN) {
            let oldest = self.oldest()?;
            self.empty(oldest);
        }
        let slab = self.slab_for(words)?;
        self.filling = slab;
        let descriptor = describe(slab as u32 * SLAB_WORDS + self.slabs[slab].used);
        self.slabs[slab].used += words;
        self.slabs[slab].keys.push(*key);
        self.touch(slab);
        self.entries.insert(*key, Entry { slab, descriptor });
        Some(descriptor)
    }
    /// Forgets a chunk whose words never came to the device.
    pub fn remove(&mut self, key: &SiftVkKey) {
        if let Some(entry) = self.entries.remove(key) {
            let keys = &mut self.slabs[entry.slab].keys;
            keys.iter().rposition(|have| have == key).map(|at| keys.swap_remove(at));
        }
    }
    fn is_free(&self, slab: &Slab) -> bool {
        slab.batch <= self.done && !slab.held
    }
    fn slab_for(&mut self, words: u32) -> Option<usize> {
        let fits = |slab: &Slab| slab.used + words <= SLAB_WORDS;
        if self.slabs.get(self.filling).is_some_and(|slab| slab.used > 0 && fits(slab)) {
            return Some(self.filling);
        }
        let open = self.slabs.iter().enumerate().filter(|(_, slab)| slab.used > 0 && fits(slab));
        let fullest = open.rev().max_by_key(|(_, slab)| slab.used).map(|(i, _)| i);
        let empty = || self.slabs.iter().position(|slab| slab.used == 0 && slab.batch <= self.done);
        fullest.or_else(empty).or_else(|| {
            let oldest = self.oldest()?;
            self.empty(oldest);
            Some(oldest)
        })
    }
    fn oldest(&self) -> Option<usize> {
        let full = self.slabs.iter().enumerate().filter(|(_, slab)| slab.used > 0 && self.is_free(slab));
        full.min_by_key(|(_, slab)| slab.stamp).map(|(i, _)| i)
    }
    fn empty(&mut self, slab: usize) {
        for key in core::mem::take(&mut self.slabs[slab].keys) {
            self.entries.remove(&key);
        }
        self.slabs[slab].used = 0;
        self.slabs[slab].generation += 1;
        self.evictions += 1;
    }
    /// Keeps the slab of a chunk until [`Self::release`]; false when the chunk is not here.
    pub fn hold(&mut self, key: &SiftVkKey) -> bool {
        let slab = self.entries.get(key).map(|entry| entry.slab);
        slab.inspect(|&slab| self.slabs[slab].held = true).is_some()
    }
    pub fn release(&mut self) {
        self.slabs.iter_mut().for_each(|slab| slab.held = false);
    }
    pub fn next_batch(&mut self) -> u64 {
        self.batch += 1;
        self.batch
    }
    pub fn batch_done(&mut self, batch: u64) {
        self.done = batch;
    }
    pub fn all_done(&mut self) {
        self.done = self.batch;
    }
    /// Tables made of the chunks here are no longer right.
    pub fn count_eviction(&mut self) {
        self.evictions += 1;
    }
    pub fn generation(&self, slab: u32) -> Option<u64> {
        self.slabs.get(slab as usize).map(|slab| slab.generation)
    }
    /// The words in use of the first `slabs` slabs: where each starts, and how many.
    pub fn used(&self, slabs: u32) -> impl Iterator<Item = (u32, u32)> {
        let used = self.slabs.iter().take(slabs as usize).enumerate().filter(|(_, slab)| slab.used > 0);
        used.map(|(i, slab)| (i as u32 * SLAB_WORDS, slab.used))
    }
    pub fn resize(&mut self, slabs: u32) {
        for slab in slabs as usize..self.slabs.len() {
            self.empty(slab);
        }
        self.slabs.resize(slabs as usize, Slab::default());
        self.slabs.shrink_to_fit();
        self.filling = 0;
    }
}
