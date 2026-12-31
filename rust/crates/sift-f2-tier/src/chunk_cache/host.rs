use core::fmt;

use sift_host::SiftError;

use crate::cache_engine::ChunkKey;
use crate::fc_shm::FcLoc;

/// The loops of the cache whose work is counted.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
#[repr(i32)]
pub enum CachePhase {
    Publish = 1,
    RecoverDir = 2,
    NextChunk = 3,
    ScatterChunk = 4,
    ReadBatch = 5,
}

/// What the cache of one backend needs of its server.
pub trait CacheHost: fmt::Debug + Sync {
    fn check_interrupts(&self) -> Result<(), SiftError>;
    fn process_is_dead(&self, pid: i32) -> bool;
    /// Counts one more open file of this process; false when it may open none.
    fn reserve_file(&self) -> bool;
    fn release_file(&self);
    fn visit(&self, phase: CachePhase);
    /// The bytes that all backends hold in a directory, once one of them has counted.
    fn quota_total(&self, dir_hash: u64) -> Option<u64>;
    fn quota_add(&self, dir_hash: u64, delta: i64);
    fn quota_set(&self, dir_hash: u64, bytes: u64);
    /// The index in shared memory, `None` when the server has no room for it.
    fn index(&self) -> Result<Option<&'static dyn SharedIndex>, SiftError>;
}

/// A chunk that the shared index gave up; its file can go.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Evicted {
    pub dir: String,
    pub key: ChunkKey,
    pub seg_id: u32,
}

/// The index of cached chunks that all backends share.
pub trait SharedIndex: fmt::Debug {
    fn register_dir(&self, dir: &str, dir_hash: u64) -> bool;
    fn directory_ready(&self, dir_hash: u64) -> bool;
    fn pin(&self, dir_hash: u64, key: ChunkKey) -> Option<FcLoc>;
    /// The chunk itself, when it was evicted while pinned and this was the last pin.
    fn unpin(&self, dir_hash: u64, key: ChunkKey) -> Option<Evicted>;
    fn insert(&self, dir_hash: u64, key: ChunkKey, loc: FcLoc, budget: u64, max_evicted: usize) -> Vec<Evicted>;
    /// True when no backend has the chunk pinned.
    fn remove(&self, dir_hash: u64, key: ChunkKey) -> bool;
    fn remove_segment(&self, dir_hash: u64, seg_id: u32);
    /// The last segment that is recovered, when this backend is the one to go on, as the one before it `is_dead`.
    fn recover_begin(&self, dir_hash: u64, is_dead: &dyn Fn(i32) -> bool) -> Option<u32>;
    fn recover_advance(&self, dir_hash: u64, seg_id: u32, next_seg_id: u32);
    fn recover_end(&self, dir_hash: u64, finished: bool);
    fn active_segment(&self, dir_hash: u64) -> u32;
    fn set_active_segment(&self, dir_hash: u64, seg_id: u32, next_seg_id: u32);
    fn next_segment(&self, dir_hash: u64) -> u32;
}
