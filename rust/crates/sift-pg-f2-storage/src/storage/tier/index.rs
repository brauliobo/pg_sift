//! The index of cached chunks in the shared memory of the server.

use core::sync::atomic::AtomicI32;

use sift_f2_tier::cache_engine::ChunkKey;
use sift_f2_tier::chunk_cache::{Evicted, SharedIndex};
use sift_f2_tier::fc_shm::{
    FC_DIR_COUNT, FC_SHARDS, FcDirState, FcEvictOut, FcLoc, FcShard, fc_dir_active_seg, fc_dir_find, fc_dir_next_seg,
    fc_dir_ready, fc_dir_recover_advance, fc_dir_recover_begin, fc_dir_recover_end, fc_dir_register,
    fc_dir_set_active_seg, fc_route,
};
use sift_pg_base::pg::shmem::ShmLock;

/// The cache directories and the chunks in them. Zero bytes are an index without either, once its locks are ready.
#[repr(C)]
#[derive(Debug)]
pub struct TierIndex {
    pub tranche: AtomicI32,
    pub dirs: ShmLock<[FcDirState; FC_DIR_COUNT]>,
    pub shards: [ShmLock<FcShard>; FC_SHARDS],
}

fn my_pid() -> i32 {
    std::process::id() as i32
}

impl TierIndex {
    fn evicted(&self, found: &[FcEvictOut]) -> Vec<Evicted> {
        if found.is_empty() {
            return Vec::new();
        }
        let dirs = self.dirs.read();
        let dir_name = |v: &FcEvictOut| {
            let d = dirs.get(usize::from(v.dir_id)).filter(|d| d.in_use);
            d.map(|d| String::from_utf8_lossy(d.path.split(|&b| b == 0).next().unwrap_or_default()).into_owned())
        };
        let name = |v: &FcEvictOut| Evicted {
            dir: dir_name(v).unwrap_or_default(),
            key: (v.hash_hi, v.hash_lo, v.idx),
            seg_id: v.seg_id,
        };
        found.iter().map(name).collect()
    }
}

impl SharedIndex for TierIndex {
    fn register_dir(&self, dir: &str, dir_hash: u64) -> bool {
        fc_dir_register(&mut *self.dirs.lock(), dir_hash, dir.as_bytes()).is_some()
    }
    fn directory_ready(&self, dir_hash: u64) -> bool {
        fc_dir_ready(&*self.dirs.read(), dir_hash)
    }
    fn pin(&self, dir_hash: u64, key: ChunkKey) -> Option<FcLoc> {
        let (shard, home) = fc_route(dir_hash, key);
        self.shards[shard].lock().pin(home, dir_hash, key)
    }
    fn unpin(&self, dir_hash: u64, key: ChunkKey) -> Option<Evicted> {
        let (shard, home) = fc_route(dir_hash, key);
        let found = self.shards[shard].lock().unpin(home, dir_hash, key);
        self.evicted(found.as_slice()).pop()
    }
    fn insert(&self, dir_hash: u64, key: ChunkKey, loc: FcLoc, budget: u64, max_evicted: usize) -> Vec<Evicted> {
        let (shard, home) = fc_route(dir_hash, key);
        let dir_id = fc_dir_find(&*self.dirs.read(), dir_hash).map_or(u8::MAX, |id| id as u8);
        let found = self.shards[shard].lock().insert(home, dir_hash, dir_id, key, loc, budget, max_evicted);
        self.evicted(&found)
    }
    fn remove(&self, dir_hash: u64, key: ChunkKey) -> bool {
        let (shard, home) = fc_route(dir_hash, key);
        self.shards[shard].lock().remove(home, dir_hash, key)
    }
    fn remove_segment(&self, dir_hash: u64, seg_id: u32) {
        for shard in &self.shards {
            shard.lock().remove_segment(dir_hash, seg_id);
        }
    }
    fn recover_begin(&self, dir_hash: u64, is_dead: &dyn Fn(i32) -> bool) -> Option<u32> {
        fc_dir_recover_begin(&mut *self.dirs.lock(), dir_hash, my_pid(), is_dead)
    }
    fn recover_advance(&self, dir_hash: u64, seg_id: u32, next_seg_id: u32) {
        fc_dir_recover_advance(&mut *self.dirs.lock(), dir_hash, seg_id, next_seg_id);
    }
    fn recover_end(&self, dir_hash: u64, finished: bool) {
        fc_dir_recover_end(&mut *self.dirs.lock(), dir_hash, my_pid(), finished);
    }
    fn active_segment(&self, dir_hash: u64) -> u32 {
        fc_dir_active_seg(&*self.dirs.read(), dir_hash)
    }
    fn set_active_segment(&self, dir_hash: u64, seg_id: u32, next_seg_id: u32) {
        fc_dir_set_active_seg(&mut *self.dirs.lock(), dir_hash, seg_id, next_seg_id);
    }
    fn next_segment(&self, dir_hash: u64) -> u32 {
        fc_dir_next_seg(&mut *self.dirs.lock(), dir_hash)
    }
}
