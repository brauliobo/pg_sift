//! The local cache of tiered parts over a store that counts its requests: the index stays within its budget, also while a peer holds the
//! lock of the directory or the directory is gone; listing and eviction take a cancel; near chunks share one request; and the backends of
//! one directory share one budget.

use std::collections::HashMap;
use std::fs::{self, File};
use std::ops::Range;
use std::path::PathBuf;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};

use sift_f2_tier::cache::parse_hex_shard;
use sift_f2_tier::chunk_cache::{
    CacheHost, CachePhase, Evicted, FetchError, ObjectId, RangeGet, RangeReader, ReadReq, ReadStage, SharedIndex,
    TierCache,
};
use sift_f2_tier::fc_shm::{
    FcDirState, FcEvictOut, FcLoc, FcSlotState, fc_dir_active_seg, fc_dir_find, fc_dir_next_seg, fc_dir_ready,
    fc_dir_recover_advance, fc_dir_recover_begin, fc_dir_recover_end, fc_dir_register, fc_dir_set_active_seg,
    fc_shard_insert_loc, fc_shard_pin_loc, fc_shard_remove, fc_shard_remove_seg, fc_shard_unpin,
};
use sift_f2_tier::wire::TierPartRef;
use sift_host::SiftError;

const CHUNK: usize = 4096;
const TRAILER: usize = 8;
const NAME: &str = "object";

fn byte_at(off: u64) -> u8 {
    (off * 131 + (off >> 8) * 17) as u8
}

#[derive(Debug, Default)]
struct Server {
    index: Option<&'static Index>,
    interrupts: AtomicUsize,
    files: AtomicUsize,
    quota: Mutex<HashMap<u64, u64>>,
}

impl CacheHost for Server {
    fn check_interrupts(&self) -> Result<(), SiftError> {
        self.interrupts.fetch_add(1, Ordering::Relaxed);
        Ok(())
    }
    fn process_is_dead(&self, _: i32) -> bool {
        false
    }
    fn reserve_file(&self) -> bool {
        self.files.fetch_add(1, Ordering::Relaxed);
        true
    }
    fn release_file(&self) {
        self.files.fetch_sub(1, Ordering::Relaxed);
    }
    fn visit(&self, _: CachePhase) {}
    fn quota_total(&self, dir_hash: u64) -> Option<u64> {
        self.quota.lock().unwrap().get(&dir_hash).copied()
    }
    fn quota_add(&self, dir_hash: u64, delta: i64) {
        let mut quota = self.quota.lock().unwrap();
        let bytes = quota.entry(dir_hash).or_default();
        *bytes = bytes.saturating_add_signed(delta);
    }
    fn quota_set(&self, dir_hash: u64, bytes: u64) {
        self.quota.lock().unwrap().insert(dir_hash, bytes);
    }
    fn index(&self) -> Option<&'static dyn SharedIndex> {
        self.index.map(|i| i as &dyn SharedIndex)
    }
}

#[derive(Debug)]
struct Shard {
    dirs: Vec<FcDirState>,
    slots: Vec<FcSlotState>,
    clock: u64,
    entries: u32,
    bytes: u64,
}

/// The shared index with a single shard.
#[derive(Debug)]
struct Index(Mutex<Shard>);

impl Index {
    fn new() -> &'static Self {
        let (dirs, slots) = (vec![FcDirState::default(); 4], vec![FcSlotState::default(); 256]);
        Box::leak(Box::new(Self(Mutex::new(Shard { dirs, slots, clock: 0, entries: 0, bytes: 0 }))))
    }
    fn with<R>(&self, f: impl FnOnce(&mut Shard) -> R) -> R {
        f(&mut self.0.lock().unwrap())
    }
    fn pins(&self) -> u32 {
        self.with(|s| s.slots.iter().map(|e| e.refcount).sum())
    }
}

fn evicted(dirs: &[FcDirState], v: FcEvictOut) -> Evicted {
    let path = dirs[usize::from(v.dir_id)].path.iter().take_while(|&&b| b != 0).copied().collect();
    Evicted { dir: String::from_utf8(path).unwrap(), key: (v.hash_hi, v.hash_lo, v.idx), seg_id: v.seg_id }
}

impl SharedIndex for Index {
    fn register_dir(&self, dir: &str, dir_hash: u64) -> bool {
        self.with(|s| fc_dir_register(&mut s.dirs, dir_hash, dir.as_bytes()).is_some())
    }
    fn directory_ready(&self, dir_hash: u64) -> bool {
        self.with(|s| fc_dir_ready(&s.dirs, dir_hash))
    }
    fn pin(&self, dir_hash: u64, (hi, lo, idx): (u64, u64, u32)) -> Option<FcLoc> {
        self.with(|s| fc_shard_pin_loc(&mut s.slots, &mut s.clock, 0, dir_hash, hi, lo, idx))
    }
    fn unpin(&self, dir_hash: u64, (hi, lo, idx): (u64, u64, u32)) -> Option<Evicted> {
        self.with(|s| fc_shard_unpin(&mut s.slots, 0, dir_hash, hi, lo, idx).map(|v| evicted(&s.dirs, v)))
    }
    fn insert(
        &self,
        dir_hash: u64,
        (hi, lo, idx): (u64, u64, u32),
        loc: FcLoc,
        budget: u64,
        max: usize,
    ) -> Vec<Evicted> {
        self.with(|s| {
            let id = fc_dir_find(&s.dirs, dir_hash).unwrap() as u8;
            let Shard { dirs, slots, clock, entries, bytes } = s;
            let found =
                fc_shard_insert_loc(slots, clock, entries, bytes, 0, dir_hash, id, hi, lo, idx, loc, budget, max);
            found.0.into_iter().map(|v| evicted(dirs, v)).collect()
        })
    }
    fn remove(&self, dir_hash: u64, (hi, lo, idx): (u64, u64, u32)) -> bool {
        self.with(|s| fc_shard_remove(&mut s.slots, &mut s.entries, &mut s.bytes, 0, dir_hash, hi, lo, idx).0)
    }
    fn remove_segment(&self, dir_hash: u64, seg_id: u32) {
        self.with(|s| fc_shard_remove_seg(&mut s.slots, &mut s.entries, &mut s.bytes, dir_hash, seg_id));
    }
    fn recover_begin(&self, dir_hash: u64) -> Option<u32> {
        self.with(|s| fc_dir_recover_begin(&mut s.dirs, dir_hash, 1, |_| false))
    }
    fn recover_advance(&self, dir_hash: u64, seg_id: u32, next_seg_id: u32) {
        self.with(|s| fc_dir_recover_advance(&mut s.dirs, dir_hash, seg_id, next_seg_id));
    }
    fn recover_end(&self, dir_hash: u64, finished: bool) {
        self.with(|s| fc_dir_recover_end(&mut s.dirs, dir_hash, 1, finished));
    }
    fn active_segment(&self, dir_hash: u64) -> u32 {
        self.with(|s| fc_dir_active_seg(&s.dirs, dir_hash))
    }
    fn set_active_segment(&self, dir_hash: u64, seg_id: u32, next_seg_id: u32) {
        self.with(|s| fc_dir_set_active_seg(&mut s.dirs, dir_hash, seg_id, next_seg_id));
    }
    fn next_segment(&self, dir_hash: u64) -> u32 {
        self.with(|s| fc_dir_next_seg(&mut s.dirs, dir_hash))
    }
}

#[derive(Debug, Default)]
struct Store {
    gets: usize,
    batches: usize,
    ranges: usize,
}

fn fill(off: u64, dst: &mut [u8]) {
    for (at, b) in (off..).zip(dst) {
        *b = byte_at(at);
    }
}

impl RangeReader for Store {
    fn get(&mut self, _: &str, off: u64, dst: &mut [u8]) -> Result<(), FetchError> {
        self.gets += 1;
        fill(off, dst);
        Ok(())
    }
    fn get_batch(&mut self, gets: &mut [RangeGet<'_>]) -> Result<(), FetchError> {
        self.batches += 1;
        self.ranges += gets.len();
        for g in gets {
            fill(g.off, g.dst);
        }
        Ok(())
    }
}

fn object(chunks: usize, hash: [u64; 2]) -> ObjectId {
    ObjectId { hash, byte_len: (chunks * CHUNK) as u64 }
}

/// A cache directory and the server of its backends.
struct Dir {
    path: PathBuf,
    server: &'static Server,
}

impl Dir {
    fn new() -> Self {
        static SERIAL: AtomicU32 = AtomicU32::new(0);
        let name = format!("tier-cache-{}-{}", std::process::id(), SERIAL.fetch_add(1, Ordering::Relaxed));
        let path = std::env::temp_dir().join(name);
        fs::create_dir(&path).unwrap();
        Self { path, server: Box::leak(Box::default()) }
    }
    /// A server that starts with an empty index over the same directory.
    fn restart(&mut self) -> &'static Index {
        let index = Index::new();
        self.server = Box::leak(Box::new(Server { index: Some(index), ..Server::default() }));
        index
    }
    fn open(&self, budget: usize) -> TierCache {
        self.open_as(budget, false)
    }
    fn open_as(&self, budget: usize, persistent: bool) -> TierCache {
        TierCache::open(self.path.to_str().unwrap(), budget as u64, CHUNK as u32, persistent, self.server).unwrap()
    }
    fn shards(&self) -> Vec<PathBuf> {
        let entries = fs::read_dir(&self.path).unwrap().map(|e| e.unwrap());
        entries.filter(|e| e.file_name().to_str().and_then(parse_hex_shard).is_some()).map(|e| e.path()).collect()
    }
    fn files(&self) -> Vec<PathBuf> {
        self.shards().iter().flat_map(|s| fs::read_dir(s).unwrap()).map(|f| f.unwrap().path()).collect()
    }
    fn bytes(&self) -> usize {
        self.files().iter().map(|f| fs::metadata(f).unwrap().len() as usize).sum()
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn read(cache: &mut TierCache, store: &mut Store, obj: ObjectId, off: usize, len: usize) {
    let mut out = vec![0; len];
    cache.read(store, NAME, obj, off as u64, &mut out, None).unwrap();
    assert!((off as u64..).zip(&out).all(|(at, &b)| b == byte_at(at)), "bytes at {off}");
}

fn read_chunks(cache: &mut TierCache, store: &mut Store, chunks: Range<usize>) {
    for i in chunks {
        read(cache, store, object(1024, [0x4321, 0x8765]), i * CHUNK, CHUNK);
    }
}

fn read_batch(cache: &mut TierCache, store: &mut Store, obj: ObjectId, offs: &[usize], len: usize) {
    let mut bufs = vec![vec![0u8; len]; offs.len()];
    let mut reqs: Vec<_> = offs.iter().zip(&mut bufs).map(|(&o, dst)| ReadReq { off: o as u64, dst }).collect();
    cache.read_batch(store, NAME, obj, &mut reqs, None).unwrap();
    for (&off, buf) in offs.iter().zip(&bufs) {
        assert!((off as u64..).zip(buf).all(|(at, &b)| b == byte_at(at)), "bytes at {off}");
    }
}

#[test]
fn cached_chunks_are_not_fetched_again() {
    let (dir, mut store) = (Dir::new(), Store::default());
    let mut cache = dir.open(256 * CHUNK);
    read_chunks(&mut cache, &mut store, 0..64);
    read_chunks(&mut cache, &mut store, 0..64);
    assert_eq!((store.gets, cache.stats().hits), (64, 64));
}

#[test]
fn a_full_cache_stays_within_its_budget() {
    let (dir, mut store) = (Dir::new(), Store::default());
    let mut cache = dir.open(16 * CHUNK);
    read_chunks(&mut cache, &mut store, 0..128);
    assert!(cache.stats().resident_chunks <= 16);
}

#[test]
fn a_peer_with_the_lock_of_the_directory_does_not_stop_eviction() {
    let (dir, mut store) = (Dir::new(), Store::default());
    let mut cache = dir.open(16 * CHUNK);
    let peer = File::open(&dir.path).unwrap();
    peer.lock().unwrap();
    read_chunks(&mut cache, &mut store, 0..64);
    assert!(cache.stats().resident_chunks <= 16);
}

#[test]
fn listing_and_eviction_take_a_cancel() {
    let (dir, mut store) = (Dir::new(), Store::default());
    read_chunks(&mut dir.open(256 * CHUNK), &mut store, 0..64);
    let before = dir.server.interrupts.load(Ordering::Relaxed);
    let cache = dir.open(16 * CHUNK);
    let checks = dir.server.interrupts.load(Ordering::Relaxed) - before;
    assert!(cache.stats().resident_chunks <= 16);
    assert!(checks >= 64 + 48, "listing 64 chunks and evicting 48 checked for a cancel {checks} times");
}

#[test]
fn a_directory_that_is_gone_keeps_the_budget() {
    let (dir, mut store) = (Dir::new(), Store::default());
    let mut cache = dir.open(16 * CHUNK);
    read_chunks(&mut cache, &mut store, 0..8);
    fs::remove_dir_all(&dir.path).unwrap();
    read_chunks(&mut cache, &mut store, 8..40);
    assert!(cache.stats().resident_chunks <= 16);
}

#[test]
fn adjacent_chunks_share_a_request_and_slices_hit() {
    let (dir, mut store) = (Dir::new(), Store::default());
    let (mut cache, obj) = (dir.open(32 * CHUNK), object(4, [0x23, 0x45]));
    read(&mut cache, &mut store, obj, 0, 4 * CHUNK);
    for off in 1..=8 {
        read(&mut cache, &mut store, obj, off, 1);
    }
    assert_eq!(store.gets, 1);
    assert!((1..=4).contains(&dir.shards().len()));
}

#[test]
fn cold_objects_are_primed_in_one_batch() {
    let (dir, mut store) = (Dir::new(), Store::default());
    let mut cache = dir.open(32 * CHUNK);
    let objects = [object(2, [1, 7]), object(3, [2, 7]), object(4, [3, 7])];
    let refs = objects.map(|o| TierPartRef { byte_len: o.byte_len, obj_hash: o.hash, ..TierPartRef::default() });
    for _ in 0..2 {
        cache.prime(&mut store, &["1", "2", "3"], &refs).unwrap();
        assert_eq!((store.batches, store.ranges), (1, 3));
        for obj in objects {
            read(&mut cache, &mut store, obj, 11, 1);
        }
        assert_eq!(store.gets, 0);
    }
}

#[test]
fn near_chunks_of_a_batch_become_few_ranges_of_one_request() {
    let (dir, mut store) = (Dir::new(), Store::default());
    let (mut cache, obj) = (dir.open(4096 * CHUNK), object(128, [0xABCD_1234, 0x5678_EF90]));
    let chunks = [0, 1, 3, 4, 5, 7, 20, 21, 22, 24, 50, 52, 53, 90, 91, 93, 94];
    read_batch(&mut cache, &mut store, obj, &chunks.map(|c| c * CHUNK + 123), 256);
    assert_eq!((store.batches, store.ranges, store.gets), (1, 4, 0));
    assert_eq!(cache.stats().coalesced_batches, 1);

    let spread: Vec<_> = (0..48).map(|i| i * 2 * CHUNK + 16).collect();
    read_batch(&mut cache, &mut store, obj, &spread, 64);
    let (hits, requests) = (cache.stats().hits, (store.batches, store.gets));
    read_batch(&mut cache, &mut store, obj, &spread, 64);
    assert_eq!((store.batches, store.gets), requests, "a warm batch makes no request");
    assert_eq!(cache.stats().hits, hits + 48);
}

#[test]
fn backends_of_one_directory_share_one_budget() {
    let (dir, mut store) = (Dir::new(), Store::default());
    let budget = 8 * (CHUNK + TRAILER);
    let mut cache = dir.open(budget);
    for i in 1..=8 {
        read(&mut cache, &mut store, object(1, [10, i]), 0, 1);
    }
    assert_eq!(dir.bytes(), budget, "all chunks stay at the limit");
    for i in 9..=10 {
        read(&mut cache, &mut store, object(1, [10, i]), 0, 1);
    }
    assert!(dir.bytes() <= budget);
    drop(cache);

    let mut peers = [(); 4].map(|()| dir.open(budget));
    for round in 1..=4 {
        for (k, peer) in (20..).zip(&mut peers) {
            read(peer, &mut store, object(1, [k, round]), 0, 1);
        }
    }
    assert!(dir.bytes() <= budget, "four backends hold {} bytes", dir.bytes());
}

#[test]
fn staged_chunks_are_stored_on_commit_and_not_before() {
    let (dir, mut store) = (Dir::new(), Store::default());
    let (mut cache, obj) = (dir.open(32 * CHUNK), object(2, [5, 5]));
    let mut fetch = |cache: &mut TierCache| {
        let (mut stage, mut out) = (ReadStage::default(), [0]);
        cache.read(&mut store, NAME, obj, 0, &mut out, Some(&mut stage)).unwrap();
        stage
    };
    assert!(fetch(&mut cache).had_miss());
    let stage = fetch(&mut cache);
    assert!(stage.had_miss() && dir.files().is_empty());
    cache.commit(obj, stage).unwrap();
    assert!(!fetch(&mut cache).had_miss());
    let stored = cache.slot_gen(obj, 0, 1);
    assert_ne!(stored, 0);
    cache.forget(obj, 0, 1);
    assert_eq!((cache.slot_gen(obj, 0, 1), dir.files().len()), (0, 0));
}

#[test]
fn a_damaged_chunk_file_is_fetched_again() {
    let (dir, mut store) = (Dir::new(), Store::default());
    let obj = object(1, [6, 6]);
    read(&mut dir.open(32 * CHUNK), &mut store, obj, 0, CHUNK);
    let file = &dir.files()[0];
    let mut bytes = fs::read(file).unwrap();
    bytes[100] ^= 1;
    fs::write(file, bytes).unwrap();
    read(&mut dir.open(32 * CHUNK), &mut store, obj, 0, CHUNK);
    assert_eq!(store.gets, 2);
}

#[test]
fn open_chunk_files_are_bounded_and_released() {
    let (dir, mut store) = (Dir::new(), Store::default());
    let mut cache = dir.open(1024 * CHUNK);
    for _ in 0..2 {
        read_chunks(&mut cache, &mut store, 0..100);
    }
    let held = dir.server.files.load(Ordering::Relaxed);
    assert!((1..=64).contains(&held), "{held} files are open");
    drop(cache);
    assert_eq!(dir.server.files.load(Ordering::Relaxed), 0);
}

#[test]
fn a_persistent_cache_serves_its_chunks_from_segments() {
    let (dir, mut store) = (Dir::new(), Store::default());
    let mut cache = dir.open_as(1024 * CHUNK, true);
    for _ in 0..2 {
        read_chunks(&mut cache, &mut store, 0..64);
    }
    assert_eq!((store.gets, dir.files().len()), (64, 0));
}

#[test]
fn a_peer_finds_chunks_through_the_shared_index() {
    let (mut dir, mut store) = (Dir::new(), Store::default());
    for persistent in [false, true] {
        let index = dir.restart();
        let mut peers = [(); 2].map(|()| dir.open_as(1024 * CHUNK, persistent));
        let obj = object(8, [30, u64::from(persistent)]);
        let gets = store.gets;
        for peer in &mut peers {
            read(peer, &mut store, obj, 0, 8 * CHUNK);
        }
        assert_eq!((store.gets - gets, peers[1].stats().shared_hits, index.pins()), (1, 8, 0));
    }
}

#[test]
fn chunks_are_found_again_after_a_restart() {
    let (mut dir, mut store) = (Dir::new(), Store::default());
    for persistent in [false, true] {
        let obj = object(8, [31, u64::from(persistent)]);
        dir.restart();
        read(&mut dir.open_as(1024 * CHUNK, persistent), &mut store, obj, 0, 8 * CHUNK);
        let gets = store.gets;
        dir.restart();
        let mut cache = dir.open_as(1024 * CHUNK, persistent);
        read(&mut cache, &mut store, obj, 0, 8 * CHUNK);
        assert_eq!((store.gets, cache.stats().hits), (gets, 8));
    }
}

#[test]
fn chunks_that_the_shared_index_evicts_lose_their_files() {
    let (mut dir, mut store) = (Dir::new(), Store::default());
    let index = dir.restart();
    let budget = 64 * (CHUNK + TRAILER);
    let mut peers = [(); 2].map(|()| dir.open(budget));
    for (peer, chunks) in peers.iter_mut().zip([0..40, 40..80]) {
        read_chunks(peer, &mut store, chunks);
    }
    let live = index.with(|s| s.entries as usize);
    assert_eq!((dir.files().len(), index.pins()), (live, 0));
    assert!(dir.bytes() <= budget);
}
