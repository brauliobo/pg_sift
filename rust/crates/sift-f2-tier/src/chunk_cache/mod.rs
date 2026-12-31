//! The local cache of one backend for the chunks of tiered objects: files of one chunk each, or segments that outlive the server. It holds
//! its directory within a budget that all backends of the directory share.

use std::fs::{self, DirBuilder, DirEntry, File};
use std::os::unix::fs::{DirBuilderExt, MetadataExt};

use sift_host::SiftError;

use crate::cache::{CacheStats, format_chunk_path, parse_chk_filename, parse_hex_shard, quota_evict_local_cap};
use crate::cache_engine::{
    CHUNK_TRAILER_LEN, CacheEntry, ChunkKey, FoundChunk, TierCacheEngine, validate_cache_open_args,
};
use crate::crypto::fnv1a_dir_hash;
use crate::fc_shm::FcLoc;
use crate::nvmeseg::parse_tmp_pid;
use crate::{TierError, TierStatus};

mod files;
mod host;
mod read;
mod segments;

use files::OpenChunks;
pub use host::{CacheHost, CachePhase, Evicted, SharedIndex};
pub use read::{ObjectId, RangeGet, RangeReader, ReadReq, ReadStage};

const EVICTED_PER_INSERT: usize = 16;

/// Why a read through the cache ended.
#[derive(Debug)]
pub enum FetchError {
    /// The store or the object is at fault.
    Tier(TierError),
    /// The server ends the statement.
    Host(SiftError),
}

impl From<TierError> for FetchError {
    fn from(e: TierError) -> Self {
        Self::Tier(e)
    }
}

impl From<SiftError> for FetchError {
    fn from(e: SiftError) -> Self {
        Self::Host(e)
    }
}

#[derive(Debug)]
pub struct TierCache {
    dir: String,
    dir_hash: u64,
    persistent: bool,
    active_seg: u32,
    next_seg: u32,
    engine: TierCacheEngine,
    open: OpenChunks,
    host: &'static dyn CacheHost,
    index: Option<&'static dyn SharedIndex>,
}

fn unlink_evicted(v: &Evicted) {
    if !v.dir.is_empty() && v.seg_id == 0 {
        let _ = fs::remove_file(format_chunk_path(&v.dir, v.key.0, v.key.1, v.key.2));
    }
}

/// A chunk that no backend may unlink while it is read.
struct Pin {
    index: &'static dyn SharedIndex,
    dir_hash: u64,
    key: ChunkKey,
}

impl Drop for Pin {
    fn drop(&mut self) {
        if let Some(v) = self.index.unpin(self.dir_hash, self.key) {
            unlink_evicted(&v);
        }
    }
}

impl TierCache {
    pub fn open(
        dir: &str,
        budget: u64,
        chunk_bytes: u32,
        persistent: bool,
        host: &'static dyn CacheHost,
    ) -> Result<Self, FetchError> {
        validate_cache_open_args(dir.len(), budget, chunk_bytes).map_err(TierError::arg)?;
        DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(dir)
            .map_err(|e| TierError::io(format!("the cache directory {dir} cannot be made: {e}")))?;
        let dir_hash = fnv1a_dir_hash(dir);
        let mut cache = Self {
            dir: dir.to_owned(),
            dir_hash,
            persistent,
            active_seg: 0,
            next_seg: 0,
            engine: TierCacheEngine::new(budget, chunk_bytes),
            open: OpenChunks::default(),
            host,
            index: host.index()?.filter(|i| i.register_dir(dir, dir_hash)),
        };
        match cache.index {
            None if persistent => {}
            None => cache.sync_directory(true)?,
            Some(i) if i.directory_ready(dir_hash) => {
                if !persistent {
                    cache.sweep_dead_tmp()?;
                }
            }
            Some(i) => {
                host.visit(CachePhase::RecoverDir);
                if persistent { cache.recover_segments(i)? } else { cache.recover_chunks(i)? }
            }
        }
        Ok(cache)
    }

    pub fn stats(&self) -> &CacheStats {
        &self.engine.stats
    }

    fn chunk_path(&self, key: ChunkKey) -> String {
        format_chunk_path(&self.dir, key.0, key.1, key.2)
    }

    fn pin(&self, key: ChunkKey) -> Result<Option<(Pin, FcLoc)>, SiftError> {
        let Some(index) = self.index else { return Ok(None) };
        let Some(loc) = index.pin(self.dir_hash, key) else { return Ok(None) };
        let pin = Pin { index, dir_hash: self.dir_hash, key };
        self.host.check_interrupts()?;
        Ok(Some((pin, loc)))
    }

    fn quota_total(&self) -> u64 {
        let resident = self.engine.stats.resident_bytes;
        self.host.quota_total(self.dir_hash).map_or(resident, |b| b.max(resident))
    }

    fn drop_entry(&mut self, key: ChunkKey) {
        let Some(e) = self.engine.remove(key) else { return };
        self.open.close(key);
        if self.index.is_none_or(|i| i.remove(self.dir_hash, key))
            && e.seg_id == 0
            && fs::remove_file(self.chunk_path(key)).is_ok()
        {
            self.host.quota_add(self.dir_hash, -((u64::from(e.bytes) + CHUNK_TRAILER_LEN) as i64));
        }
    }

    fn publish(&mut self, e: &CacheEntry) {
        let Some(index) = self.index else { return };
        let victims = index.insert(self.dir_hash, e.key, e.loc(), self.engine.budget, EVICTED_PER_INSERT);
        self.host.visit(CachePhase::Publish);
        for v in victims {
            if v.dir == self.dir && self.engine.find(v.key).is_some() {
                self.drop_entry(v.key);
            } else {
                unlink_evicted(&v);
            }
            self.engine.stats.evictions += 1;
        }
    }

    fn adopt_peer(&mut self, key: ChunkKey, bytes: u32) -> bool {
        let found = fs::metadata(self.chunk_path(key)).is_ok_and(|m| m.len() == u64::from(bytes) + CHUNK_TRAILER_LEN);
        if found {
            self.engine.add(key, bytes);
        }
        found
    }

    fn evict_down_to(&mut self, bytes: u64) -> Result<(), SiftError> {
        while self.engine.stats.resident_bytes > bytes {
            self.host.check_interrupts()?;
            let Some(key) = self.engine.lru_key() else { break };
            self.drop_entry(key);
            self.engine.stats.evictions += 1;
        }
        Ok(())
    }

    fn evict_for_quota(&mut self, extra: u64, may_sync: bool) -> Result<(), SiftError> {
        let (budget, resident) = (self.engine.budget, self.engine.stats.resident_bytes);
        let Some(cap) = quota_evict_local_cap(self.quota_total(), resident, budget, extra) else {
            return Ok(());
        };
        self.evict_down_to(cap)?;
        if may_sync && self.quota_total().saturating_add(extra) > budget {
            self.sync_directory(true)?;
            self.evict_down_to(budget.saturating_sub(extra))?;
        }
        Ok(())
    }

    fn record_fetched(&mut self, bytes: u64) -> Result<(), SiftError> {
        let need_sync = self.engine.record_fetched(bytes, self.index.is_some());
        self.evict_for_quota(0, true)?;
        if need_sync { self.sync_directory(false) } else { Ok(()) }
    }

    fn lock_dir(&self) -> Result<File, TierError> {
        let locked = File::open(&self.dir).and_then(|root| root.lock().map(|()| root));
        locked.map_err(|e| TierError::new(TierStatus::Io, format!("locking the cache directory {}: {e}", self.dir)))
    }

    fn sync_directory(&mut self, initial: bool) -> Result<(), SiftError> {
        if let Ok(root) = File::open(&self.dir)
            && root.try_lock().is_ok()
        {
            self.adopt_shards(initial)?;
            self.engine.unsynced_bytes = 0;
        }
        self.evict_for_quota(0, false)
    }

    fn recover_chunks(&mut self, index: &'static dyn SharedIndex) -> Result<(), FetchError> {
        let _root = self.lock_dir()?;
        if index.directory_ready(self.dir_hash) {
            return Ok(());
        }
        self.adopt_shards(true)?;
        for e in self.engine.entries_lru_to_mru() {
            self.publish(&e);
        }
        self.open.close_all();
        self.engine.forget_index();
        index.recover_end(self.dir_hash, true);
        Ok(())
    }

    /// The name of a file that is complete; a file that its dead writer left is removed.
    fn finished_name(&self, ent: &DirEntry) -> Option<String> {
        let name = ent.file_name().into_string().ok()?;
        if !name.contains(".tmp.") {
            return Some(name);
        }
        let pid = parse_tmp_pid(&name).and_then(|p| i32::try_from(p).ok()).filter(|&p| p > 0);
        if pid.is_none_or(|p| self.host.process_is_dead(p)) {
            let _ = fs::remove_file(ent.path());
        }
        None
    }

    fn shards(&self) -> Result<Vec<u8>, SiftError> {
        let mut out = Vec::new();
        for ent in fs::read_dir(&self.dir).into_iter().flatten().flatten() {
            self.host.check_interrupts()?;
            out.extend(ent.file_name().to_str().and_then(parse_hex_shard));
        }
        Ok(out)
    }

    fn list_shard(&self, shard: u8, found: &mut Vec<FoundChunk>) -> Result<(), SiftError> {
        for ent in fs::read_dir(format!("{}/{shard:02x}", self.dir)).into_iter().flatten().flatten() {
            self.host.check_interrupts()?;
            let Some((hi, lo, idx)) = self.finished_name(&ent).and_then(|n| parse_chk_filename(&n)) else { continue };
            let Ok(meta) = ent.metadata() else { continue };
            let Some(bytes) = meta.len().checked_sub(CHUNK_TRAILER_LEN) else { continue };
            if (1..=u64::from(self.engine.chunk_bytes)).contains(&bytes) && self.engine.find((hi, lo, idx)).is_none() {
                let mtime_ns = meta.mtime().saturating_mul(1_000_000_000).saturating_add(meta.mtime_nsec());
                found.push(FoundChunk { hi, lo, idx, bytes: bytes as u32, mtime_ns });
            }
        }
        Ok(())
    }

    fn sweep_dead_tmp(&self) -> Result<(), SiftError> {
        let Ok(root) = File::open(&self.dir) else { return Ok(()) };
        if root.try_lock().is_err() {
            return Ok(());
        }
        for shard in self.shards()? {
            for ent in fs::read_dir(format!("{}/{shard:02x}", self.dir)).into_iter().flatten().flatten() {
                self.host.check_interrupts()?;
                let _ = self.finished_name(&ent);
            }
        }
        Ok(())
    }

    fn adopt_shards(&mut self, initial: bool) -> Result<(), SiftError> {
        let shards = if initial { self.shards()? } else { vec![self.engine.next_shard_cursor()] };
        let mut found = Vec::new();
        for shard in shards {
            self.list_shard(shard, &mut found)?;
        }
        self.engine.adopt_found_chunks(&mut found);
        if initial {
            self.host.quota_set(self.dir_hash, self.engine.stats.resident_bytes);
        }
        self.evict_for_quota(0, false)
    }
}
