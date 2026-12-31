use std::fs::{self, File, OpenOptions};
use std::os::unix::fs::{FileExt, OpenOptionsExt};
use std::path::Path;

use sift_host::SiftError;

use super::files::{HeldFile, reads_exactly};
use super::{FetchError, SharedIndex, TierCache};
use crate::cache_engine::ChunkKey;
use crate::crypto::crc32c_extend;
use crate::fc_shm::FcLoc;
use crate::nvmeseg::{
    CHUNK_MAGIC, ChunkTrailer, NVME_SEG_MAGIC, NVME_SEG_MAX_ENTRIES, NVME_SEG_VERSION, NvmeSegEntry, NvmeSegFooter,
    NvmeSegHeader, load_seg_index, parse_seg_name, seg_target_bytes,
};

/// A segment that takes one more chunk.
struct OpenSegment {
    id: u32,
    file: File,
    hdr: NvmeSegHeader,
    entries: Vec<NvmeSegEntry>,
}

/// Lets the next backend go on with the recovery when this one stops.
struct Recovery {
    index: &'static dyn SharedIndex,
    dir_hash: u64,
    finished: bool,
}

impl Drop for Recovery {
    fn drop(&mut self) {
        self.index.recover_end(self.dir_hash, self.finished);
    }
}

impl TierCache {
    fn segment_path(&self, seg_id: u32) -> String {
        format!("{}/seg-{seg_id:08x}.nvme", self.dir)
    }

    fn list_segments(&self) -> Result<Vec<(u32, u64)>, SiftError> {
        let mut out = Vec::new();
        for ent in fs::read_dir(&self.dir).into_iter().flatten().flatten() {
            self.host.check_interrupts()?;
            if let Some(seg_id) = self.finished_name(&ent).and_then(|n| parse_seg_name(&n))
                && let Ok(meta) = ent.metadata()
                && meta.is_file()
            {
                out.push((seg_id, meta.len()));
            }
        }
        sift_host::sort::sort_unstable_by_key(&mut out[..], |&(seg_id, _)| seg_id);
        Ok(out)
    }

    fn evict_segments(&mut self, keep: u32) -> Result<(), SiftError> {
        let segments = self.list_segments()?;
        let mut total: u64 = segments.iter().map(|&(_, bytes)| bytes).sum();
        for (seg_id, bytes) in segments.into_iter().filter(|&(seg_id, _)| seg_id != keep) {
            if total <= self.engine.budget {
                break;
            }
            if fs::remove_file(self.segment_path(seg_id)).is_ok() {
                total = total.saturating_sub(bytes);
                if let Some(index) = self.index {
                    index.remove_segment(self.dir_hash, seg_id);
                }
                self.engine.stats.evictions += 1;
            }
        }
        Ok(())
    }

    fn segment_with_room(&self, seg_id: u32, bytes: u32) -> Option<OpenSegment> {
        if seg_id == 0 {
            return None;
        }
        let path = self.segment_path(seg_id);
        let Some((hdr, entries)) = load_seg_index(Path::new(&path), seg_id) else {
            let _ = fs::remove_file(&path);
            return None;
        };
        let need = hdr.data_end
            + u64::from(bytes)
            + ChunkTrailer::WIRE_SIZE as u64
            + (u64::from(hdr.index_count) + 1) * NvmeSegEntry::WIRE_SIZE as u64
            + NvmeSegFooter::WIRE_SIZE as u64;
        let fits = need <= u64::from(seg_target_bytes(self.engine.budget)) || hdr.index_count == 0;
        if hdr.index_count >= NVME_SEG_MAX_ENTRIES || !fits {
            return None;
        }
        let file = OpenOptions::new().read(true).write(true).open(&path).ok()?;
        Some(OpenSegment { id: seg_id, file, hdr, entries })
    }

    fn new_segment(&mut self) -> Option<OpenSegment> {
        let id = if let Some(index) = self.index {
            index.next_segment(self.dir_hash)
        } else {
            self.next_seg += 1;
            self.next_seg
        };
        let mut options = OpenOptions::new();
        options.read(true).write(true).create(true).truncate(true).mode(0o600);
        let file = options.open(self.segment_path(id)).ok()?;
        let hdr = NvmeSegHeader {
            magic: NVME_SEG_MAGIC,
            version: NVME_SEG_VERSION,
            hdr_size: NvmeSegHeader::WIRE_SIZE as u16,
            seg_id: id,
            data_end: NvmeSegHeader::WIRE_SIZE as u64,
            ..NvmeSegHeader::default()
        };
        Some(OpenSegment { id, file, hdr, entries: Vec::new() })
    }

    /// Appends a chunk to the active segment; `None` when the directory does not take it.
    pub(super) fn store_segment_chunk(&mut self, key: ChunkKey, payload: &[u8]) -> Result<Option<FcLoc>, SiftError> {
        let bytes = payload.len() as u32;
        let trailer = ChunkTrailer::new(payload);
        let Ok(_root) = self.lock_dir() else { return Ok(None) };
        let active = self.index.map_or(self.active_seg, |i| i.active_segment(self.dir_hash));
        let Some(OpenSegment { id, file, mut hdr, mut entries }) =
            self.segment_with_room(active, bytes).or_else(|| self.new_segment())
        else {
            return Ok(None);
        };
        let off = hdr.data_end as u32;
        let loc = FcLoc { bytes, seg_id: id, seg_off: off, payload_crc: trailer.crc32c };
        entries.push(NvmeSegEntry {
            hash_hi: key.0,
            hash_lo: key.1,
            idx: key.2,
            off,
            bytes,
            payload_crc32c: trailer.crc32c,
            pad: 0,
        });
        let (index_bytes, footer) = hdr.finalize_segment(off, bytes, &entries);
        let written = file
            .write_all_at(payload, u64::from(off))
            .and_then(|()| file.write_all_at(&trailer.encode(), u64::from(off) + u64::from(bytes)))
            .and_then(|()| file.write_all_at(&index_bytes, hdr.index_off))
            .and_then(|()| file.write_all_at(&footer.encode(), hdr.index_off + index_bytes.len() as u64))
            .and_then(|()| file.write_all_at(&hdr.encode(), 0));
        if written.is_err() {
            return Ok(None);
        }
        if let Some(index) = self.index {
            index.set_active_segment(self.dir_hash, id, id.wrapping_add(1));
        }
        self.active_seg = id;
        self.next_seg = self.next_seg.max(id);
        self.evict_segments(id)?;
        Ok(Some(loc))
    }

    pub(super) fn read_segment_chunk(&self, loc: FcLoc, from: u32, dst: &mut [u8], scratch: &mut Vec<u8>) -> bool {
        let wanted = from as usize..from as usize + dst.len();
        if loc.seg_id == 0 || wanted.end > loc.bytes as usize {
            return false;
        }
        let Some(file) = HeldFile::open(&self.segment_path(loc.seg_id), self.host) else { return false };
        scratch.resize(scratch.len().max(loc.bytes as usize), 0);
        let payload = &mut scratch[..loc.bytes as usize];
        let mut trailer = [0u8; ChunkTrailer::WIRE_SIZE];
        let valid = reads_exactly(&file, payload, u64::from(loc.seg_off))
            && reads_exactly(&file, &mut trailer, u64::from(loc.seg_off) + u64::from(loc.bytes))
            && ChunkTrailer::decode(&trailer).is_ok_and(|t| t.magic == CHUNK_MAGIC && t.crc32c == loc.payload_crc)
            && crc32c_extend(0, payload) == loc.payload_crc;
        if valid {
            dst.copy_from_slice(&payload[wanted]);
        }
        valid
    }

    pub(super) fn recover_segments(&mut self, index: &'static dyn SharedIndex) -> Result<(), FetchError> {
        let dir_hash = self.dir_hash;
        let _root = self.lock_dir()?;
        if index.directory_ready(dir_hash) {
            return Ok(());
        }
        let is_dead = |pid| self.host.process_is_dead(pid);
        let Some(recovered) = index.recover_begin(dir_hash, &is_dead) else { return Ok(()) };
        let mut recovery = Recovery { index, dir_hash, finished: false };
        let mut max_seg = recovered;
        for (seg_id, _) in self.list_segments()? {
            self.host.check_interrupts()?;
            max_seg = max_seg.max(seg_id);
            let path = self.segment_path(seg_id);
            if seg_id <= recovered || !Path::new(&path).exists() {
                continue;
            }
            if let Some((_, entries)) = load_seg_index(Path::new(&path), seg_id) {
                for e in &entries {
                    let loc = FcLoc { bytes: e.bytes, seg_id, seg_off: e.off, payload_crc: e.payload_crc32c };
                    index.insert(dir_hash, (e.hash_hi, e.hash_lo, e.idx), loc, self.engine.budget, 0);
                }
            } else {
                let _ = fs::remove_file(&path);
            }
            index.recover_advance(dir_hash, seg_id, max_seg.wrapping_add(1));
        }
        self.evict_segments(0)?;
        if max_seg > 0 {
            index.set_active_segment(dir_hash, 0, max_seg.wrapping_add(1));
        }
        recovery.finished = true;
        Ok(())
    }
}
