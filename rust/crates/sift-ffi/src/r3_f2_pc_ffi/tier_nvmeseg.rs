//! Live C-ABI cutover replacing `src/col/f2/tier/nvmeseg.c`, backed by
//! `sift-f2-tier::nvmeseg` and `sift-f2-tier::crypto`.

use crate::r3_f2_pc_ffi::tier_fc_api::sift_fc_dir_get_active_seg;
use crate::r3_f2_pc_ffi::tier_fc_api::sift_fc_dir_next_seg_id;
use crate::r3_f2_pc_ffi::tier_fc_api::sift_fc_dir_set_active_seg;
use crate::r3_f2_pc_ffi::tier_fc_api::sift_fc_directory_ready;
use crate::r3_f2_pc_ffi::tier_fc_api::sift_fc_recover_advance;
use crate::r3_f2_pc_ffi::tier_fc_api::sift_fc_recover_begin;
use crate::r3_f2_pc_ffi::tier_fc_api::sift_fc_recover_end;
use crate::r3_f2_pc_ffi::tier_fc_api::sift_fc_shm_remove_seg;
use core::ffi::c_int;
use core::mem::size_of;
use core::ptr;
use std::fs::{self, File, OpenOptions};
use std::os::unix::fs::{FileExt, OpenOptionsExt};
use std::os::unix::io::AsRawFd;
use std::path::Path;

use sift_f2_tier::crypto::crc32c_extend;
use sift_f2_tier::nvmeseg::{
    CHUNK_MAGIC, ChunkTrailer, NVME_SEG_MAGIC, NVME_SEG_MAX_ENTRIES, NVME_SEG_VERSION,
    NvmeSegCache, NvmeSegEntry, NvmeSegFooter, NvmeSegHeader,
};
use sift_host::SiftError;

use crate::c_host::sift_host_check_interrupts;
use crate::f2_storage::tier::SiftTierErrC;

use super::tier_cache_ffi::{
    CSiftTierCache, c_dir_str, host_mut, lock_cache_dir_ex, next_non_tmp_entry,
    sift_fc_shm_insert_loc,
};

const LOCK_EX: c_int = 2;

/// C-ABI mirror of `SiftFcLoc` (16 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CFcLoc {
    pub bytes: u32,
    pub seg_id: u32,
    pub seg_off: u32,
    pub payload_crc: u32,
}

const _: () = assert!(size_of::<CFcLoc>() == 16);

unsafe extern "C" {
    fn flock(fd: c_int, operation: c_int) -> c_int;
    fn AcquireExternalFD() -> bool;
    fn ReleaseExternalFD();
}

fn pwrite_all(f: &File, mut buf: &[u8], mut off: u64) -> bool {
    while !buf.is_empty() {
        match f.write_at(buf, off) {
            Ok(0) => return false,
            Ok(n) => {
                buf = &buf[n..];
                off += n as u64;
            }
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => return false,
        }
    }
    true
}

pub(crate) fn pread_exact(f: &File, mut buf: &mut [u8], mut off: u64) -> bool {
    while !buf.is_empty() {
        match f.read_at(buf, off) {
            Ok(0) => return false,
            Ok(n) => {
                buf = &mut buf[n..];
                off += n as u64;
            }
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => return false,
        }
    }
    true
}

fn list_segments(dir: &str, check_int: bool) -> Result<Vec<(u32, u64)>, SiftError> {
    let Ok(rd) = fs::read_dir(dir) else {
        return Ok(Vec::new());
    };
    let mut out = Vec::new();
    for ent in rd.flatten() {
        if check_int {
            crate::guard::host_try(|eb| {
                // SAFETY: checks interrupts under `SIFT_HOST_TRY`.
                unsafe { sift_host_check_interrupts(eb) }
            })?;
        }
        let Some((name_s, path)) = next_non_tmp_entry(dir, &ent) else {
            continue;
        };
        let Some(sid) = NvmeSegCache::parse_seg_name(&name_s) else {
            continue;
        };
        if let Ok(m) = fs::metadata(&path)
            && m.is_file()
        {
            out.push((sid, m.len()));
        }
    }
    out.sort_unstable_by_key(|&(sid, _)| sid);
    Ok(out)
}

fn enforce_seg_budget_locked(c: &mut CSiftTierCache, dir: &str, keep_seg_id: u32) {
    let Ok(segs) = list_segments(dir, false) else {
        return;
    };
    let budget = c.budget;
    let use_shm = c.use_shm;
    let dir_hash = c.dir_hash;
    let mut total: u64 = segs.iter().map(|&(_, b)| b).sum();
    for (sid, fbytes) in segs {
        if total <= budget {
            break;
        }
        if sid == keep_seg_id {
            continue;
        }
        let path = format!("{dir}/seg-{sid:08x}.nvme");
        if fs::remove_file(&path).is_ok() {
            total = total.saturating_sub(fbytes);
            if use_shm {
                sift_fc_shm_remove_seg(dir_hash, sid);
            }
            c.st.evictions = c.st.evictions.wrapping_add(1);
            if !c.engine.is_null() {
                // SAFETY: `c.engine` is a live `TierCacheHost` when non-null.
                let host = unsafe { host_mut(c) };
                host.engine.stats.evictions = host.engine.stats.evictions.wrapping_add(1);
            }
        }
    }
}

pub(crate) fn nvme_store_chunk_rs(
    c: &mut CSiftTierCache,
    hi: u64,
    lo: u64,
    idx: u32,
    pslice: &[u8],
    loc_out: &mut CFcLoc,
) -> bool {
    let dir = c_dir_str(&c.dir);
    let budget = c.budget;
    let use_shm = c.use_shm;
    let dir_hash = c.dir_hash;
    let bytes = pslice.len() as u32;
    let target = NvmeSegCache::default_target_bytes(budget);
    let trailer = ChunkTrailer::new(pslice);
    let crc = trailer.crc32c;

    let Ok(dir_file) = File::open(&dir) else {
        return false;
    };
    // SAFETY: `flock` on open directory fd; unlocked automatically when `dir_file` drops.
    if unsafe { flock(dir_file.as_raw_fd(), LOCK_EX) } != 0 {
        return false;
    }

    let mut seg_id = if use_shm {
        sift_fc_dir_get_active_seg(dir_hash)
    } else {
        c.nvme_active_seg
    };

    let mut file_opt: Option<File> = None;
    let mut hdr = NvmeSegHeader::default();
    let mut entries: Vec<NvmeSegEntry> = Vec::new();
    let mut rec_off = NvmeSegHeader::WIRE_SIZE as u32;

    if seg_id > 0 {
        let path = format!("{dir}/seg-{seg_id:08x}.nvme");
        if let Some((loaded_hdr, loaded_entries, _)) =
            NvmeSegCache::load_seg_index(Path::new(&path), seg_id)
        {
            let need = loaded_hdr.data_end
                + u64::from(bytes)
                + ChunkTrailer::WIRE_SIZE as u64
                + (u64::from(loaded_hdr.index_count) + 1) * NvmeSegEntry::WIRE_SIZE as u64
                + NvmeSegFooter::WIRE_SIZE as u64;
            if loaded_hdr.index_count < NVME_SEG_MAX_ENTRIES
                && (need <= u64::from(target) || loaded_hdr.index_count == 0)
            {
                if let Ok(f) = OpenOptions::new().read(true).write(true).open(&path) {
                    hdr = loaded_hdr;
                    rec_off = hdr.data_end as u32;
                    entries = loaded_entries;
                    file_opt = Some(f);
                } else {
                    seg_id = 0;
                }
            } else {
                seg_id = 0;
            }
        } else {
            let _ = fs::remove_file(&path);
            seg_id = 0;
        }
    }

    let file = match file_opt {
        Some(f) => f,
        None => {
            seg_id = if use_shm {
                sift_fc_dir_next_seg_id(dir_hash)
            } else {
                let next = c.nvme_next_seg.wrapping_add(1);
                c.nvme_next_seg = next;
                next
            };
            let path = format!("{dir}/seg-{seg_id:08x}.nvme");
            let Ok(f) = OpenOptions::new()
                .read(true)
                .write(true)
                .create(true)
                .truncate(true)
                .mode(0o600)
                .open(&path)
            else {
                return false;
            };
            hdr = NvmeSegHeader {
                magic: NVME_SEG_MAGIC,
                version: NVME_SEG_VERSION,
                hdr_size: NvmeSegHeader::WIRE_SIZE as u16,
                seg_id,
                data_end: NvmeSegHeader::WIRE_SIZE as u64,
                ..NvmeSegHeader::default()
            };
            rec_off = NvmeSegHeader::WIRE_SIZE as u32;
            entries.clear();
            f
        }
    };

    entries.push(NvmeSegEntry {
        hash_hi: hi,
        hash_lo: lo,
        idx,
        off: rec_off,
        bytes,
        payload_crc32c: crc,
        pad: 0,
    });
    let (entries_b, ftr) = hdr.finalize_segment(rec_off, bytes, &entries);

    let ok = pwrite_all(&file, pslice, u64::from(rec_off))
        && pwrite_all(
            &file,
            &trailer.encode(),
            u64::from(rec_off) + u64::from(bytes),
        )
        && pwrite_all(&file, &entries_b, hdr.index_off)
        && pwrite_all(&file, &ftr.encode(), hdr.index_off + entries_b.len() as u64)
        && pwrite_all(&file, &hdr.encode(), 0);
    drop(file);

    if ok {
        if use_shm {
            sift_fc_dir_set_active_seg(dir_hash, seg_id, seg_id.wrapping_add(1));
        }
        c.nvme_active_seg = seg_id;
        if seg_id >= c.nvme_next_seg {
            c.nvme_next_seg = seg_id;
        }
        enforce_seg_budget_locked(c, &dir, seg_id);
        *loc_out = CFcLoc {
            bytes,
            seg_id,
            seg_off: rec_off,
            payload_crc: crc,
        };
    }
    ok
}

pub(crate) fn nvme_read_chunk_rs(
    c: &CSiftTierCache,
    l: &CFcLoc,
    from: u32,
    dst: &mut [u8],
    scratch: &mut Vec<u8>,
) -> Result<bool, SiftError> {
    if l.seg_id == 0 || from.saturating_add(dst.len() as u32) > l.bytes {
        return Ok(false);
    }
    // SAFETY: non-throwing PG fd accounting.
    if !unsafe { AcquireExternalFD() } {
        return Ok(false);
    }
    struct FdGuard;
    impl Drop for FdGuard {
        fn drop(&mut self) {
            // SAFETY: balances `AcquireExternalFD`.
            unsafe { ReleaseExternalFD() };
        }
    }
    let _fd_guard = FdGuard;

    let dir = c_dir_str(&c.dir);
    let path = format!("{dir}/seg-{:08x}.nvme", l.seg_id);
    let Ok(f) = File::open(&path) else {
        return Ok(false);
    };
    if scratch.len() < c.chunk_bytes as usize {
        scratch.resize(c.chunk_bytes as usize, 0);
    }
    let payload = &mut scratch[..l.bytes as usize];
    let mut tr_b = [0u8; ChunkTrailer::WIRE_SIZE];
    let mut ok = false;
    if pread_exact(&f, payload, u64::from(l.seg_off))
        && pread_exact(&f, &mut tr_b, u64::from(l.seg_off) + u64::from(l.bytes))
        && let Ok(tr) = ChunkTrailer::decode(&tr_b)
        && tr.magic == CHUNK_MAGIC
        && tr.crc32c == l.payload_crc
        && crc32c_extend(0, payload) == l.payload_crc
    {
        let start = from as usize;
        dst.copy_from_slice(&payload[start..start + dst.len()]);
        ok = true;
    }
    Ok(ok)
}

pub(crate) fn nvme_recover_incremental_rs(
    c: &mut CSiftTierCache,
    tier_err: *mut SiftTierErrC,
) -> Result<bool, SiftError> {
    let dir = c_dir_str(&c.dir);
    let dir_hash = c.dir_hash;
    let budget = c.budget;

    let Some(dir_file) = lock_cache_dir_ex(&dir, tier_err) else {
        return Ok(false);
    };
    if sift_fc_directory_ready(dir_hash, false) {
        return Ok(true);
    }
    let mut last_seg_id = 0u32;
    // SAFETY: non-throwing SHM recovery claim.
    if !unsafe { sift_fc_recover_begin(dir_hash, &mut last_seg_id) } {
        return Ok(true);
    }

    struct RecoverGuard {
        dir_hash: u64,
        finished: bool,
    }
    impl Drop for RecoverGuard {
        fn drop(&mut self) {
            sift_fc_recover_end(self.dir_hash, self.finished);
        }
    }
    let mut guard = RecoverGuard {
        dir_hash,
        finished: false,
    };

    let segs = list_segments(&dir, true)?;
    let mut max_seg = last_seg_id;
    for (sid, _) in segs {
        crate::guard::host_try(|eb| {
            // SAFETY: checks interrupts under `SIFT_HOST_TRY`.
            unsafe { sift_host_check_interrupts(eb) }
        })?;
        if sid > max_seg {
            max_seg = sid;
        }
        if sid <= last_seg_id {
            continue;
        }
        let path = format!("{dir}/seg-{sid:08x}.nvme");
        if !Path::new(&path).exists() {
            continue;
        }
        let Some((_, entries, _)) = NvmeSegCache::load_seg_index(Path::new(&path), sid) else {
            let _ = fs::remove_file(&path);
            sift_fc_recover_advance(dir_hash, sid, max_seg.wrapping_add(1));
            continue;
        };
        for e in &entries {
            let loc = CFcLoc {
                bytes: e.bytes,
                seg_id: sid,
                seg_off: e.off,
                payload_crc: e.payload_crc32c,
            };
            // SAFETY: non-throwing SHM insert.
            unsafe {
                let _ = sift_fc_shm_insert_loc(
                    dir_hash,
                    e.hash_hi,
                    e.hash_lo,
                    e.idx,
                    &loc,
                    budget,
                    ptr::null_mut(),
                    0,
                );
            }
        }
        sift_fc_recover_advance(dir_hash, sid, max_seg.wrapping_add(1));
    }
    enforce_seg_budget_locked(c, &dir, 0);
    if max_seg > 0 {
        sift_fc_dir_set_active_seg(dir_hash, 0, max_seg.wrapping_add(1));
    }
    guard.finished = true;
    drop(guard);
    drop(dir_file);
    Ok(true)
}
