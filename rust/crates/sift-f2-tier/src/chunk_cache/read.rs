use std::fs::{self, DirBuilder};
use std::io::{ErrorKind, Write};
use std::os::unix::fs::{DirBuilderExt, MetadataExt};
use std::path::Path;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use sift_host::SiftError;

use super::files::{HeldFile, new_file, reads_exactly};
use super::{CachePhase, FetchError, TierCache};
use crate::TierError;
use crate::cache::{TierReadReq, chunk_bytes_of, chunk_shard, next_covered_chunk};
use crate::cache_engine::{
    BatchGetRange, CHUNK_TRAILER_LEN, ChunkKey, copy_slice_into, prime_target_chunk, try_append_batch_get,
};
use crate::crypto::crc32c_extend;
use crate::nvmeseg::{CHUNK_MAGIC, ChunkTrailer};
use crate::wire::{SIFT_TIER_MAX_RUN_BYTES, SIFT_TIER_OBJ_V2, TierPartRef, TierRefTail};

const MTIME_REFRESH_SECS: i64 = 60;
static TMP_SERIAL: AtomicU32 = AtomicU32::new(0);

/// One range of an object and the memory it is read into.
#[derive(Debug)]
pub struct RangeGet<'a> {
    pub key: &'a str,
    pub off: u64,
    pub dst: &'a mut [u8],
}

/// Where the cache reads what it does not hold.
pub trait RangeReader {
    fn get(&mut self, key: &str, off: u64, dst: &mut [u8]) -> Result<(), FetchError>;
    fn get_batch(&mut self, gets: &mut [RangeGet<'_>]) -> Result<(), FetchError>;
}

/// One read of an object through the cache.
#[derive(Debug)]
pub struct ReadReq<'a> {
    pub off: u64,
    pub dst: &'a mut [u8],
}

/// The content that the chunks of an object are filed under.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct ObjectId {
    pub hash: [u64; 2],
    pub byte_len: u64,
}

impl ObjectId {
    fn chunk(&self, idx: u32) -> ChunkKey {
        (self.hash[0], self.hash[1], idx)
    }

    fn end_of(&self, off: u64, len: u64) -> Option<u64> {
        off.checked_add(len).filter(|&end| end <= self.byte_len)
    }
}

/// Fetched chunks that are stored once the reader has verified them.
#[derive(Debug, Default)]
pub struct ReadStage {
    chunks: Vec<(u32, Vec<u8>)>,
    had_miss: bool,
}

impl ReadStage {
    pub fn had_miss(&self) -> bool {
        self.had_miss
    }

    fn push(&mut self, idx: u32, piece: &[u8]) {
        self.had_miss = true;
        if self.chunks.iter().all(|(i, _)| *i != idx) {
            self.chunks.push((idx, piece.to_vec()));
        }
    }
}

fn unix_secs() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64)
}

fn write_chunk_file(tmp: &str, path: &str, payload: &[u8], trailer: [u8; 8]) -> std::io::Result<()> {
    let mut f = new_file(tmp)?;
    let written = f.write_all(payload).and_then(|()| f.write_all(&trailer)).and_then(|()| fs::rename(tmp, path));
    if written.is_err() {
        let _ = fs::remove_file(tmp);
    }
    written
}

impl TierCache {
    fn open_chunk(&mut self, key: ChunkKey, scratch: &mut Vec<u8>) -> bool {
        if self.open.get(key).is_some() {
            return true;
        }
        let Some(&e) = self.engine.find(key) else { return false };
        self.open.make_room();
        let Some(file) = HeldFile::open(&self.chunk_path(key), self.host) else { return false };
        let Ok(meta) = file.metadata() else { return false };
        if meta.len() != u64::from(e.bytes) + CHUNK_TRAILER_LEN {
            return false;
        }
        if !e.fresh {
            scratch.resize(scratch.len().max(e.bytes as usize), 0);
            let payload = &mut scratch[..e.bytes as usize];
            let mut trailer = [0u8; ChunkTrailer::WIRE_SIZE];
            let valid = reads_exactly(&file, payload, 0)
                && reads_exactly(&file, &mut trailer, u64::from(e.bytes))
                && ChunkTrailer::decode(&trailer)
                    .is_ok_and(|t| t.magic == CHUNK_MAGIC && t.crc32c == crc32c_extend(0, payload));
            if !valid {
                return false;
            }
        }
        if let Some(e) = self.engine.find_mut(key) {
            e.fresh = false;
            e.mtime_sec = meta.mtime();
        }
        self.open.insert(key, file);
        true
    }

    fn serve_hit(
        &mut self,
        key: ChunkKey,
        from: u32,
        dst: &mut [u8],
        scratch: &mut Vec<u8>,
    ) -> Result<bool, SiftError> {
        let Some(&e) = self.engine.find(key) else { return Ok(false) };
        let pinned = self.pin(key)?;
        if self.persistent && e.seg_id > 0 {
            let loc = pinned.as_ref().map_or_else(|| e.loc(), |(_, loc)| *loc);
            if !self.read_segment_chunk(loc, from, dst, scratch) {
                return Ok(false);
            }
        } else {
            if !self.open_chunk(key, scratch) {
                return Ok(false);
            }
            let Some(file) = self.open.get(key) else { return Ok(false) };
            if !reads_exactly(file, dst, u64::from(from)) {
                return Ok(false);
            }
            let now = unix_secs();
            if let Some(e) = self.engine.find_mut(key)
                && now - e.mtime_sec > MTIME_REFRESH_SECS
                && file.set_modified(SystemTime::now()).is_ok()
            {
                e.mtime_sec = now;
            }
        }
        self.engine.touch(key);
        self.engine.stats.hits += 1;
        Ok(true)
    }

    fn store_failed(&mut self) -> Result<bool, SiftError> {
        self.engine.store_errors += 1;
        Ok(false)
    }

    fn store(&mut self, key: ChunkKey, payload: &[u8]) -> Result<bool, SiftError> {
        let bytes = payload.len() as u32;
        if self.persistent {
            let Some(loc) = self.store_segment_chunk(key, payload)? else { return self.store_failed() };
            let e = self.engine.add(key, bytes);
            e.set_loc(loc);
            e.fresh = true;
            let e = *e;
            self.publish(&e);
            return Ok(true);
        }
        let file_bytes = u64::from(bytes) + CHUNK_TRAILER_LEN;
        self.evict_for_quota(file_bytes, true)?;
        let shard = format!("{}/{:02x}", self.dir, chunk_shard(key.0, key.1, key.2));
        if DirBuilder::new().mode(0o700).create(&shard).is_err() && !Path::new(&shard).exists() {
            return self.store_failed();
        }
        let path = self.chunk_path(key);
        let existed = Path::new(&path).exists();
        let tmp = format!("{path}.tmp.{}.{}", std::process::id(), TMP_SERIAL.fetch_add(1, Ordering::Relaxed));
        let trailer = ChunkTrailer::new(payload).encode();
        let mut written = write_chunk_file(&tmp, &path, payload, trailer);
        if let Err(e) = &written
            && matches!(e.kind(), ErrorKind::StorageFull | ErrorKind::QuotaExceeded)
        {
            self.evict_down_to(self.engine.stats.resident_bytes / 2)?;
            written = write_chunk_file(&tmp, &path, payload, trailer);
        }
        if written.is_err() {
            return self.store_failed();
        }
        if !existed && self.engine.find(key).is_none() {
            self.host.quota_add(self.dir_hash, file_bytes as i64);
        }
        let e = self.engine.add(key, bytes);
        e.fresh = true;
        let e = *e;
        self.publish(&e);
        Ok(true)
    }

    fn lookup(&mut self, obj: ObjectId, idx: u32) -> Result<bool, SiftError> {
        let key = obj.chunk(idx);
        if self.engine.find(key).is_some() {
            return Ok(true);
        }
        if let Some((pin, loc)) = self.pin(key)? {
            let adopted = if !self.persistent {
                self.adopt_peer(key, loc.bytes)
            } else if loc.seg_id > 0 {
                self.engine.add(key, loc.bytes).set_loc(loc);
                true
            } else {
                false
            };
            let index = pin.index;
            drop(pin);
            if adopted {
                self.engine.stats.shared_hits += 1;
            } else {
                index.remove(self.dir_hash, key);
            }
            return Ok(adopted);
        }
        Ok(!self.persistent && self.adopt_peer(key, chunk_bytes_of(self.engine.chunk_bytes, obj.byte_len, idx)))
    }

    /// Drops what the cache holds of a range, so that the next read fetches it again.
    pub fn forget(&mut self, obj: ObjectId, off: u64, len: u64) {
        for key in self.engine.forget_range_keys(obj.hash[0], obj.hash[1], off, len) {
            self.drop_entry(key);
        }
    }

    pub fn commit(&mut self, obj: ObjectId, stage: ReadStage) -> Result<(), SiftError> {
        let mut committed = 0;
        for (idx, data) in &stage.chunks {
            if self.engine.find(obj.chunk(*idx)).is_none() {
                self.store(obj.chunk(*idx), data)?;
                committed += data.len() as u64;
            }
        }
        if committed > 0 { self.record_fetched(committed) } else { Ok(()) }
    }

    /// A number that changes when a chunk of the range is stored again, and 0 when one is missing.
    pub fn slot_gen(&self, obj: ObjectId, off: u64, len: u64) -> u64 {
        self.engine.slot_gen(obj.hash[0], obj.hash[1], obj.byte_len, off, len)
    }

    pub fn has_range(&mut self, obj: ObjectId, off: u64, len: u64) -> Result<bool, SiftError> {
        if len == 0 {
            return Ok(true);
        }
        let Some(last) = off.checked_add(len - 1) else { return Ok(false) };
        let cb = u64::from(self.engine.chunk_bytes);
        for idx in off / cb..=last / cb {
            if !self.lookup(obj, idx as u32)? {
                return Ok(false);
            }
        }
        Ok(true)
    }

    fn keep(&mut self, key: ChunkKey, piece: &[u8], stage: Option<&mut ReadStage>) -> Result<bool, SiftError> {
        self.engine.stats.misses += 1;
        match stage {
            Some(stage) => {
                stage.push(key.2, piece);
                Ok(false)
            }
            None if self.engine.find(key).is_some() => Ok(false),
            None => self.store(key, piece),
        }
    }

    fn count_fetches(&mut self, fetches: usize, bytes: u64) {
        self.engine.stats.fetches += fetches as u64;
        self.engine.stats.fetched_bytes += bytes;
    }

    /// Reads a range of the object `name`. With a stage, fetched chunks wait there until [`Self::commit`].
    pub fn read(
        &mut self,
        store: &mut dyn RangeReader,
        name: &str,
        obj: ObjectId,
        off: u64,
        dst: &mut [u8],
        mut stage: Option<&mut ReadStage>,
    ) -> Result<(), FetchError> {
        let len = dst.len() as u64;
        if len == 0 {
            return Ok(());
        }
        let Some(end_off) = obj.end_of(off, len) else {
            let msg = format!("the range [{off}, +{len}) is outside the object of {} bytes", obj.byte_len);
            return Err(TierError::arg(msg).into());
        };
        let chunk_bytes = self.engine.chunk_bytes;
        let cb = u64::from(chunk_bytes);
        let (mut i, last) = ((off / cb) as u32, ((end_off - 1) / cb) as u32);
        let (mut scratch, mut run) = (Vec::new(), Vec::new());
        while i <= last {
            self.host.check_interrupts()?;
            if self.lookup(obj, i)?
                && let Some(bytes) = self.engine.find(obj.chunk(i)).map(|e| e.bytes)
            {
                let start = u64::from(i) * cb;
                let (a, z) = (off.max(start), end_off.min(start + u64::from(bytes)));
                let part = &mut dst[(a - off) as usize..(z - off) as usize];
                if self.serve_hit(obj.chunk(i), (a - start) as u32, part, &mut scratch)? {
                    i += 1;
                    continue;
                }
                self.drop_entry(obj.chunk(i));
            }
            let mut end = i;
            for next in i + 1..=last {
                if u64::from(next - i + 1) * cb > u64::from(SIFT_TIER_MAX_RUN_BYTES) || self.lookup(obj, next)? {
                    break;
                }
                end = next;
            }
            let run_bytes = u64::from(end - i) * cb + u64::from(chunk_bytes_of(chunk_bytes, obj.byte_len, end));
            run.resize(run_bytes as usize, 0);
            store.get(name, u64::from(i) * cb, &mut run)?;
            self.count_fetches(1, run_bytes);
            for (j, piece) in (i..=end).zip(run.chunks(chunk_bytes as usize)) {
                copy_slice_into(chunk_bytes, off, dst, j, piece);
                self.keep(obj.chunk(j), piece, stage.as_deref_mut())?;
            }
            if stage.is_none() {
                self.record_fetched(run_bytes)?;
            }
            i = end + 1;
        }
        Ok(())
    }

    /// Reads many ranges of the object `name`; chunks that are near each other are fetched as one range, and the ranges in one request.
    pub fn read_batch(
        &mut self,
        store: &mut dyn RangeReader,
        name: &str,
        obj: ObjectId,
        reqs: &mut [ReadReq<'_>],
        mut stage: Option<&mut ReadStage>,
    ) -> Result<(), FetchError> {
        let host = self.host;
        host.visit(CachePhase::ReadBatch);
        let wanted: Vec<_> = reqs.iter().map(|q| TierReadReq { off: q.off, len: q.dst.len() as u64 }).collect();
        if wanted.iter().any(|q| q.len > 0 && obj.end_of(q.off, q.len).is_none()) {
            return Err(TierError::arg(format!("a read is outside object {name}")).into());
        }
        let chunk_bytes = self.engine.chunk_bytes;
        let cb = u64::from(chunk_bytes);
        let mut scatter = |idx: u32, piece: &[u8]| {
            host.visit(CachePhase::ScatterChunk);
            for q in reqs.iter_mut().filter(|q| !q.dst.is_empty()) {
                copy_slice_into(chunk_bytes, q.off, q.dst, idx, piece);
            }
        };
        let next_chunk = |at: u64| {
            host.visit(CachePhase::NextChunk);
            Some(next_covered_chunk(&wanted, chunk_bytes, at)).filter(|&next| next != u64::MAX)
        };
        let (mut scratch, mut hit) = (Vec::new(), Vec::new());
        let mut at = next_chunk(0);
        while at.is_some() {
            let mut plans: Vec<BatchGetRange> = Vec::new();
            let mut batch_bytes = 0;
            while let Some(idx) = at {
                host.check_interrupts()?;
                let key = obj.chunk(idx as u32);
                let len = chunk_bytes_of(chunk_bytes, obj.byte_len, key.2);
                if self.lookup(obj, key.2)? {
                    hit.resize(len as usize, 0);
                    if self.serve_hit(key, 0, &mut hit, &mut scratch)? {
                        scatter(key.2, &hit);
                        at = next_chunk(idx + 1);
                        continue;
                    }
                    self.drop_entry(key);
                }
                let Some(added) = try_append_batch_get(&mut plans, chunk_bytes, idx * cb, len, batch_bytes) else {
                    break;
                };
                batch_bytes += added;
                at = next_chunk(idx + 1);
            }
            let mut bufs: Vec<Vec<u8>> = plans.iter().map(|p| vec![0; p.len as usize]).collect();
            match (&plans[..], &mut bufs[..]) {
                ([], _) => break,
                ([plan], [buf]) => store.get(name, plan.off, buf)?,
                _ => {
                    let ranges = plans.iter().zip(&mut bufs);
                    let mut gets: Vec<_> = ranges.map(|(p, dst)| RangeGet { key: name, off: p.off, dst }).collect();
                    store.get_batch(&mut gets)?;
                    self.engine.stats.coalesced_batches += 1;
                }
            }
            for (plan, buf) in plans.iter().zip(&bufs) {
                for (idx, piece) in ((plan.off / cb) as u32..).zip(buf.chunks(chunk_bytes as usize)) {
                    scatter(idx, piece);
                    let stored = self.keep(obj.chunk(idx), piece, stage.as_deref_mut())?;
                    if stored && !self.persistent && next_chunk(u64::from(idx)) == Some(u64::from(idx)) {
                        self.open_chunk(obj.chunk(idx), &mut scratch);
                    }
                }
            }
            self.count_fetches(plans.len(), batch_bytes);
            if stage.is_none() {
                self.record_fetched(batch_bytes)?;
            }
        }
        Ok(())
    }

    /// Fetches the chunk that opens each object in one request, when all of them fit.
    pub fn prime(
        &mut self,
        store: &mut dyn RangeReader,
        names: &[&str],
        refs: &[TierPartRef],
    ) -> Result<(), FetchError> {
        let chunk_bytes = self.engine.chunk_bytes;
        let mut items = Vec::new();
        let mut total = 0u64;
        for (&name, r) in names.iter().zip(refs) {
            let root = match r.tail {
                TierRefTail::V2(v2) => (v2.root_off, v2.root_len),
                _ => (0, 0),
            };
            let is_v2 = r.flags & SIFT_TIER_OBJ_V2 != 0;
            let Some((idx, len)) = prime_target_chunk(chunk_bytes, is_v2, root.0, root.1, r.byte_len) else { continue };
            let obj = ObjectId { hash: r.obj_hash, byte_len: r.byte_len };
            if !self.lookup(obj, idx)? {
                items.push((name, r, obj.chunk(idx), vec![0u8; len as usize]));
                total += u64::from(len);
            }
        }
        let room = total + items.len() as u64 * CHUNK_TRAILER_LEN;
        if items.is_empty() || total > u64::from(SIFT_TIER_MAX_RUN_BYTES) || room > self.engine.budget {
            return Ok(());
        }
        self.evict_for_quota(room, true)?;
        let off_of = |key: ChunkKey| u64::from(key.2) * u64::from(chunk_bytes);
        if let [(name, _, key, buf)] = &mut items[..] {
            store.get(name, off_of(*key), buf)?;
        } else {
            let gets = items.iter_mut().map(|(key, _, chunk, dst)| RangeGet { key, off: off_of(*chunk), dst });
            store.get_batch(&mut gets.collect::<Vec<_>>())?;
        }
        for (_, r, key, buf) in &items {
            let root_is_wrong = match r.tail {
                TierRefTail::V2(v2) if r.flags & SIFT_TIER_OBJ_V2 != 0 => {
                    let at = v2.root_off.saturating_sub(off_of(*key)) as usize;
                    let root = buf.get(at..at + v2.root_len as usize);
                    root.is_some_and(|b| crc32c_extend(0, b) != v2.root_crc32c)
                }
                _ => false,
            };
            if !root_is_wrong {
                self.store(*key, buf)?;
            }
        }
        self.engine.stats.misses += items.len() as u64;
        self.count_fetches(items.len(), total);
        self.record_fetched(total)?;
        Ok(())
    }
}
