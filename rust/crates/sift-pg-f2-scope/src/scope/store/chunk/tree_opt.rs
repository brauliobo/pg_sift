//! Optional-stream reader and top-level `sift_ctree_read` (`src/col/f2/scope/chunk_tree.c`).

use core::ffi::{CStr, c_void};
use core::mem::size_of;
use core::{ptr, slice};
use sift_pg_base::host_result;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_scope_store::chunk_wire::{
    SIFT_SCOPE_CHUNK_BYTES, SIFT_SCOPE_OPT_DIR_BLK, SIFT_SCOPE_OPT_RAW_BIT, SIFT_SCOPE_OPT_VAR_BIT,
};
use sift_f2_wire::page::crc32c;
use sift_host::SiftError;

use crate::c::{sift_host_lz4_decompress, sift_host_zstd_decompress};
use crate::scope::store::CScopeEmSpan;
use crate::scope::store::CSiftScopeEntityMonthEntry;
use crate::scope::store::MAX_ALLOC_SIZE;
use crate::scope::store::SIFT_SCOPE_EXTENT_BIT;
use crate::scope::store::chunk::part_pack::CScopeOptSubEntry;
use crate::scope::store::chunk::tree_read::SIFT_CC_ALG_LZ4;
use crate::scope::store::chunk::tree_read::SIFT_CC_ALG_ZSTD;
use crate::scope::store::chunk::tree_read::cx_alloc;
use crate::scope::store::chunk::tree_read::hot_put;
use crate::scope::store::chunk::tree_read::packed_read;
use crate::scope::store::chunk::tree_read::part_gen_of;
use crate::scope::store::chunk::tree_read::read_em_ranges;
use crate::scope::store::chunk::tree_read::reader_cached;
use crate::scope::store::chunk::tree_read::reader_compact_read;
use crate::scope::store::chunk::tree_read::reader_hot_hdr_read;
use crate::scope::store::chunk::tree_read::reader_sub_read;
use crate::scope::store::chunk::tree_read::scope_sub_is_reused;
use crate::scope::store::chunk::tree_read::seg_corrupt;
use crate::scope::store::chunk::tree_read::sift_f2b_hook_colz_require;
use crate::scope::store::chunk::tree_types::CScopeChunkReader;
use crate::scope::store::chunk::tree_types::CScopeOptCache;
use crate::scope::store::chunk::tree_types::CScopeOptSubSlot;
use crate::scope::store::chunk::tree_types::CScopePackedRange;
use crate::scope::store::chunk::tree_types::SIFT_SCOPE_OPT_INLINE_ENTS;
use crate::scope::store::chunk::tree_types::SIFT_SCOPE_OPT_LRU_SLOTS;
use crate::scope::store::chunk::tree_types::SIFT_SCOPE_OPT_MAX_CACHED_ENTS;
use crate::scope::store::chunk::tree_types::SIFT_SCOPE_STREAM_COLD_BASE;
use crate::scope::store::chunk::tree_types::SIFT_SCOPE_STREAM_DICT;
use crate::scope::store::chunk::tree_types::SIFT_SCOPE_STREAM_DSET;
use crate::scope::store::chunk::tree_types::SIFT_SCOPE_STREAM_EM;
use crate::scope::store::chunk::tree_types::SIFT_SCOPE_STREAM_HOT_BASE;
use crate::scope::store::chunk::tree_types::SIFT_SCOPE_STREAM_LAZY_GROUPS;
use crate::scope::store::chunk::tree_types::SIFT_SCOPE_STREAM_MONTHMAP;
use crate::scope::store::chunk::tree_types::SIFT_SCOPE_STREAM_OPT_DIR;
use crate::scope::store::chunk::tree_types::SIFT_SCOPE_STREAM_ROUTE;
use crate::scope::store::chunk::tree_types::compute_sub_key;
use crate::scope::store::chunk::tree_types::range_within;
use crate::scope::store::host_palloc;
use crate::scope::store::host_pfree;
#[inline]
fn opt_blob_has(b: CScopePackedRange, off: u64) -> bool {
    b.raw_len > 0 && off >= b.raw_off && off < b.raw_off + b.raw_len
}

fn opt_index_read(
    r: &mut CScopeChunkReader,
    sid: u32,
    b: CScopePackedRange,
    slot: usize,
) -> Result<(), SiftError> {
    // SAFETY: pointer, alignment, and lifetime invariants are upheld by the surrounding bounds checks.
    unsafe {
        let key = compute_sub_key(r, part_gen_of(r), b.blob_off, b.blob_len, sid, u32::MAX);
        if !r.verify {
            let mut bytes = 0u32;
            let cached =
                crate::scope::store::hot_cache::sift_scope_hot_sub_get(&raw const key, &mut bytes);
            if !cached.is_null() {
                let oc = &mut r.opt_cache[slot];
                oc.is_var = bytes != 4;
                oc.has_entries = oc.is_var;
                if oc.is_var {
                    let max_bytes = SIFT_SCOPE_OPT_INLINE_ENTS * size_of::<CScopeOptSubEntry>();
                    if (bytes as usize) > max_bytes
                        || !(bytes as usize).is_multiple_of(size_of::<CScopeOptSubEntry>())
                    {
                        return Err(SiftError::CorruptIndex {
                            msg: "invalid cached scope optional stream index size".to_owned(),
                            detail: String::new(),
                        });
                    }
                    oc.cnt = bytes / (size_of::<CScopeOptSubEntry>() as u32);

                    ptr::copy_nonoverlapping(
                        cached,
                        oc.entries.as_mut_ptr().cast::<u8>(),
                        bytes as usize,
                    );
                }
                return Ok(());
            }
        }
        let mut marker = 0u32;
        if b.blob_len >= 8 {
            let mut mb = [0u8; 4];
            packed_read(r, b.blob_off, &mut mb)?;
            marker = u32::from_le_bytes(mb);
        }
        let is_var = marker == SIFT_SCOPE_OPT_VAR_BIT;
        r.opt_cache[slot].is_var = is_var;
        r.opt_cache[slot].has_entries = false;
        let mut cached_bytes = 0usize;
        if is_var {
            let mut cb = [0u8; 4];
            packed_read(r, b.blob_off + b.blob_len - 4, &mut cb)?;
            let cnt = u32::from_le_bytes(cb);
            let esz = size_of::<CScopeOptSubEntry>() as u64;
            if cnt == 0 || u64::from(cnt) * esz + 8 > b.blob_len {
                return seg_corrupt(r, c"Truncated scope opt sub-chunk index.");
            }
            let idx_off = b.blob_off + b.blob_len - 4 - u64::from(cnt) * esz;
            r.opt_cache[slot].cnt = cnt;
            r.opt_cache[slot].idx_off = idx_off;
            if (cnt as usize) > SIFT_SCOPE_OPT_INLINE_ENTS {
                if cnt <= SIFT_SCOPE_OPT_MAX_CACHED_ENTS {
                    let ebytes = (cnt as usize) * size_of::<CScopeOptSubEntry>();
                    let ext = cx_alloc(r.cx, ebytes)?;
                    let eslice = slice::from_raw_parts_mut(ext, ebytes);
                    packed_read(r, idx_off, eslice)?;
                    r.opt_cache[slot].ext_entries = ext.cast::<CScopeOptSubEntry>();
                    r.opt_cache[slot].has_entries = true;
                }
                return Ok(());
            }
            cached_bytes = (cnt as usize) * size_of::<CScopeOptSubEntry>();
            let mut tmp = vec![0u8; cached_bytes];
            packed_read(r, idx_off, &mut tmp)?;

            ptr::copy_nonoverlapping(
                tmp.as_ptr(),
                r.opt_cache[slot].entries.as_mut_ptr().cast::<u8>(),
                cached_bytes,
            );

            r.opt_cache[slot].has_entries = true;
        }
        if !r.verify && !r.no_put {
            let payload: &[u8] = if is_var {
                slice::from_raw_parts(
                    r.opt_cache[slot].entries.as_ptr().cast::<u8>(),
                    cached_bytes,
                )
            } else {
                slice::from_raw_parts((&raw const marker).cast::<u8>(), 4)
            };
            let _ = hot_put(&key, r.relhash, payload)?;
        }
        Ok(())
    }
}

#[allow(clippy::too_many_arguments)]
fn opt_lru_read_sub(
    r: &mut CScopeChunkReader,
    slot: usize,
    b: CScopePackedRange,
    sid: u32,
    idx: u32,
    e: CScopeOptSubEntry,
    alg: i32,
    what: &CStr,
    can_hot: bool,
    check_crc: bool,
    count_stats: bool,
    in_off: u32,
    n: u32,
    out: *mut u8,
) -> Result<(), SiftError> {
    // SAFETY: pointer, alignment, and lifetime invariants are upheld by the surrounding bounds checks.
    unsafe {
        let mut victim_idx = 0usize;
        if !r.verify {
            let oc = &mut r.opt_cache[slot];
            for s in 0..SIFT_SCOPE_OPT_LRU_SLOTS {
                let sl: &CScopeOptSubSlot = &oc.lru[s];
                if sl.valid
                    && sl.sub_idx == idx
                    && sl.sub_len == e.raw_len
                    && !sl.sub_bytes.is_null()
                {
                    if sl.used != oc.lru_clock {
                        oc.lru_clock += 1;
                        oc.lru[s].used = oc.lru_clock;
                    }

                    ptr::copy_nonoverlapping(
                        oc.lru[s].sub_bytes.add(in_off as usize),
                        out,
                        n as usize,
                    );

                    return Ok(());
                }
                if sl.used < oc.lru[victim_idx].used {
                    victim_idx = s;
                }
            }
        }
        let key = compute_sub_key(r, part_gen_of(r), b.blob_off, b.blob_len, sid, idx);
        let reused = scope_sub_is_reused(r, &key);
        if can_hot && reader_cached(r, &key, in_off, n, e.raw_len, out, reused)? {
            return Ok(());
        }
        let clen = e.comp_len & !SIFT_SCOPE_OPT_RAW_BIT;
        if e.blob_off + u64::from(clen) > b.blob_len {
            return seg_corrupt(r, c"Truncated scope opt sub-chunk payload.");
        }
        let vslot = r.opt_cache[slot].lru[victim_idx];
        let mut raw_ptr = vslot.sub_bytes;
        if vslot.sub_cap < e.raw_len {
            let nb = cx_alloc(r.cx, e.raw_len as usize)?;
            if !raw_ptr.is_null() {
                host_pfree(raw_ptr);
            }
            raw_ptr = nb;
            r.opt_cache[slot].lru[victim_idx].sub_bytes = nb;
            r.opt_cache[slot].lru[victim_idx].sub_cap = e.raw_len;
        }
        r.opt_cache[slot].lru[victim_idx].valid = false;
        let raw_slice = slice::from_raw_parts_mut(raw_ptr, e.raw_len as usize);
        if (e.comp_len & SIFT_SCOPE_OPT_RAW_BIT) != 0 {
            if clen != e.raw_len {
                return seg_corrupt(r, c"Invalid raw scope opt sub-chunk length.");
            }
            packed_read(r, b.blob_off + e.blob_off, raw_slice)?;
        } else {
            let mut cbuf = vec![0u8; (clen as usize).max(1)];
            packed_read(r, b.blob_off + e.blob_off, &mut cbuf[..clen as usize])?;
            let mut eb = SiftErrBuf::zeroed();
            host_result!(sift_f2b_hook_colz_require(alg, what.as_ptr()))?;
            crate::try_status!(if alg == i32::from(SIFT_CC_ALG_ZSTD) {

                sift_host_zstd_decompress(
                    cbuf.as_ptr(),
                    clen as usize,
                    raw_ptr,
                    e.raw_len as usize,
                    &mut eb,
                )

        } else {

                sift_host_lz4_decompress(
                    cbuf.as_ptr(),
                    clen as usize,
                    raw_ptr,
                    e.raw_len as usize,
                    &mut eb,
                )

        } => seg_corrupt(r, c"Damaged scope opt sub-chunk."));
            #[cfg(feature = "testing")]
            if count_stats {
                (*crate::scope::store::chunk::tree_types::sift_f2_scope_chunk_stats.as_ptr())
                    .decompressed_bytes += i64::from(e.raw_len);
            }
            let _ = count_stats;
        }
        if check_crc && crc32c(raw_slice) != e.crc {
            return seg_corrupt(r, c"scope opt sub-chunk checksum mismatch.");
        }
        ptr::copy_nonoverlapping(raw_ptr.add(in_off as usize), out, n as usize);
        if can_hot && !r.verify && !r.no_put {
            let _ = hot_put(&key, r.relhash, raw_slice)?;
        }
        if !r.verify {
            let oc = &mut r.opt_cache[slot];
            oc.lru_clock += 1;
            oc.lru[victim_idx].valid = true;
            oc.lru[victim_idx].sub_idx = idx;
            oc.lru[victim_idx].sub_len = e.raw_len;
            oc.lru[victim_idx].used = oc.lru_clock;
        }
        Ok(())
    }
}

fn read_opt_entry(
    r: &mut CScopeChunkReader,
    slot: usize,
    idx: u32,
) -> Result<CScopeOptSubEntry, SiftError> {
    let oc: &CScopeOptCache = &r.opt_cache[slot];
    if oc.has_entries {
        let ptr = if !oc.ext_entries.is_null() {
            oc.ext_entries
        } else {
            oc.entries.as_ptr()
        };
        // SAFETY: `idx < oc.cnt`.
        return Ok(unsafe { *ptr.add(idx as usize) });
    }
    let idx_off = oc.idx_off;
    let mut raw = [0u8; size_of::<CScopeOptSubEntry>()];
    packed_read(
        r,
        idx_off + u64::from(idx) * (size_of::<CScopeOptSubEntry>() as u64),
        &mut raw,
    )?;
    // SAFETY: `CScopeOptSubEntry` is `#[repr(C)]` plain data.
    Ok(unsafe { ptr::read_unaligned(raw.as_ptr().cast::<CScopeOptSubEntry>()) })
}

fn opt_blob_read(
    r: &mut CScopeChunkReader,
    sid: u32,
    b: CScopePackedRange,
    off: u64,
    len: u64,
    dst: *mut u8,
) -> Result<u64, SiftError> {
    let take = len.min(b.raw_off + b.raw_len - off);
    let slot = match sid {
        SIFT_SCOPE_STREAM_DSET => 0,
        SIFT_SCOPE_STREAM_LAZY_GROUPS => 1,
        SIFT_SCOPE_STREAM_ROUTE => 3,
        _ => 2,
    };
    if !r.opt_cache[slot].checked {
        opt_index_read(r, sid, b, slot)?;
        r.opt_cache[slot].checked = true;
    }
    if !r.opt_cache[slot].is_var {
        let use_planes = sid == SIFT_SCOPE_STREAM_ROUTE;
        let pbase = if use_planes { r.route_start } else { 0 };
        reader_sub_read(
            r,
            sid,
            b.blob_off,
            b.blob_len,
            b.raw_len,
            pbase,
            use_planes,
            off - b.raw_off,
            take,
            dst,
        )?;
        return Ok(take);
    }
    let mut pos = off - b.raw_off;
    let mut rem = take;
    let mut out = dst;
    while rem > 0 {
        let mut lo = 0u32;
        let mut hi = r.opt_cache[slot].cnt;
        let mut found: Option<(u32, CScopeOptSubEntry)> = None;
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            let m = read_opt_entry(r, slot, mid)?;
            if pos < m.raw_off {
                hi = mid;
            } else if pos >= m.raw_off + u64::from(m.raw_len) {
                lo = mid + 1;
            } else {
                found = Some((mid, m));
                break;
            }
        }
        let Some((fidx, e)) = found else {
            return seg_corrupt(r, c"Scope opt sub-chunk lookup out of range.").map(|()| 0);
        };
        if e.raw_len == 0 || pos < e.raw_off || pos >= e.raw_off + u64::from(e.raw_len) {
            return seg_corrupt(r, c"Scope opt sub-chunk lookup out of range.").map(|()| 0);
        }
        let in_off = (pos - e.raw_off) as u32;
        let n = rem.min(u64::from(e.raw_len - in_off)) as u32;
        opt_lru_read_sub(
            r,
            slot,
            b,
            sid,
            fidx,
            e,
            i32::from(SIFT_CC_ALG_ZSTD),
            c"scope opt sub-chunk",
            (e.raw_len as usize) <= SIFT_SCOPE_CHUNK_BYTES,
            false,
            true,
            in_off,
            n,
            out,
        )?;
        pos += u64::from(n);
        // SAFETY: advancing within caller output buffer.
        out = unsafe { out.add(n as usize) };
        rem -= u64::from(n);
    }
    Ok(take)
}

fn opt_dir_read(
    r: &mut CScopeChunkReader,
    b: CScopePackedRange,
    off: u64,
    len: u64,
    dst: *mut u8,
) -> Result<u64, SiftError> {
    let take = len.min(b.raw_off + b.raw_len - off);
    let slot = 4usize;
    if !r.opt_cache[slot].checked {
        if b.blob_len < 8 {
            return seg_corrupt(r, c"Truncated scope opt_dir blob.").map(|()| 0);
        }
        opt_index_read(r, SIFT_SCOPE_STREAM_OPT_DIR, b, slot)?;
        if !r.opt_cache[slot].is_var || r.opt_cache[slot].cnt == 0 {
            return seg_corrupt(r, c"Invalid scope opt_dir block count.").map(|()| 0);
        }
        r.opt_cache[slot].checked = true;
    }
    let blk_u64 = SIFT_SCOPE_OPT_DIR_BLK as u64;
    let mut pos = off - b.raw_off;
    let mut rem = take;
    let mut out = dst;
    while rem > 0 {
        let idx = (pos / blk_u64) as u32;
        let in_off = (pos % blk_u64) as u32;
        if idx >= r.opt_cache[slot].cnt {
            return seg_corrupt(r, c"Scope opt_dir block index out of range.").map(|()| 0);
        }
        let e = read_opt_entry(r, slot, idx)?;
        if e.raw_len == 0 || in_off >= e.raw_len || (e.raw_len as usize) > SIFT_SCOPE_OPT_DIR_BLK {
            return seg_corrupt(r, c"Invalid scope opt_dir block entry.").map(|()| 0);
        }
        let n = rem.min(u64::from(e.raw_len - in_off)) as u32;
        opt_lru_read_sub(
            r,
            slot,
            b,
            SIFT_SCOPE_STREAM_OPT_DIR,
            idx,
            e,
            i32::from(SIFT_CC_ALG_LZ4),
            c"scope opt_dir block",
            true,
            true,
            false,
            in_off,
            n,
            out,
        )?;
        pos += u64::from(n);
        // SAFETY: advancing within caller output buffer.
        out = unsafe { out.add(n as usize) };
        rem -= u64::from(n);
    }
    Ok(take)
}

/// Replaces `sift_scope_ctree_opt_blob_valid` (`src/col/f2/scope/chunk_tree.c`).
///
/// # Safety
/// `r` and `b` must be valid pointers.
pub(crate) unsafe fn sift_scope_ctree_opt_blob_valid(
    r_ptr: *const CScopeChunkReader,
    b_ptr: &CScopePackedRange,
    raw_lim: u64,
    packed_len: u64,
) -> bool {
    if r_ptr.is_null() {
        return false;
    }
    // SAFETY: `r_ptr` and `b_ptr` are valid.
    let (r, b) = unsafe { (&*r_ptr, *b_ptr) };
    if b.raw_len == 0 {
        return true;
    }
    if !range_within(b.raw_off, b.raw_len, raw_lim) {
        return false;
    }
    if (b.blob_off & SIFT_SCOPE_EXTENT_BIT) != 0 {
        let slot = ((b.blob_off & !SIFT_SCOPE_EXTENT_BIT) >> 32) as u32;
        let local = u64::from(b.blob_off as u32);
        if slot >= r.nextents || r.extents.is_null() {
            return false;
        }
        // SAFETY: `slot < r.nextents`.
        let ext = unsafe { *r.extents.add(slot as usize) };
        return ext.len > 0 && range_within(local, b.blob_len, ext.len);
    }
    range_within(b.blob_off, b.blob_len, packed_len)
}

fn em_span_ok(s: CScopeEmSpan, cubes: u64, packed: u64) -> bool {
    if s.raw_off != cubes
        || s.blob_off != packed
        || s.raw_len == 0
        || s.blob_len == 0
        || s.encoded_len == 0
    {
        return false;
    }
    if s.entries != 0 {
        let rl = s.raw_len as usize;
        rl <= SIFT_SCOPE_CHUNK_BYTES
            && rl.is_multiple_of(size_of::<CSiftScopeEntityMonthEntry>())
            && (s.encoded_len as usize) <= SIFT_SCOPE_CHUNK_BYTES * 2
    } else {
        s.raw_len == s.encoded_len
    }
}

#[allow(clippy::too_many_arguments)]
fn read_plain_aux(
    r: &mut CScopeChunkReader,
    stream_id: u32,
    blob_off: u64,
    blob_len: u64,
    raw_len: u64,
    loc: u64,
    take: u64,
    dst: *mut u8,
) -> Result<(), SiftError> {
    reader_sub_read(
        r, stream_id, blob_off, blob_len, raw_len, 0, false, loc, take, dst,
    )
}

/// Replaces `sift_scope_ctree_read_em_directory` (`src/col/f2/scope/chunk_tree.c`).
///
/// # Safety
/// `r_ptr`, `ok_out`, and `err` must be valid pointers.
pub(crate) unsafe fn sift_rs_f2b_ctree_read_em_dir(
    r_ptr: *mut CScopeChunkReader,
    packed_len: u64,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let _f = || {
            let r = &mut *r_ptr;
            *ok_out = false;
            if r.em_len < 4 || !range_within(r.em_off, r.em_len, packed_len) {
                return Ok(());
            }
            let mut nb = [0u8; 4];
            packed_read(r, r.em_off + r.em_len - 4, &mut nb)?;
            let n = u32::from_le_bytes(nb);
            let size = u64::from(n) * (size_of::<CScopeEmSpan>() as u64);
            if n == 0 || size > MAX_ALLOC_SIZE as u64 || size > r.em_len - 4 {
                return Ok(());
            }
            let spans_ptr = host_palloc(size as usize, false)?.cast::<CScopeEmSpan>();
            r.em_spans = spans_ptr;
            r.nem_spans = n;
            r.em_cached = u32::MAX;
            let raw_slice = slice::from_raw_parts_mut(spans_ptr.cast::<u8>(), size as usize);
            packed_read(r, r.em_off + r.em_len - 4 - size, raw_slice)?;
            let spans = slice::from_raw_parts(spans_ptr, n as usize);
            let mut cubes = 0u64;
            let mut packed = 0u64;
            for s in spans {
                if !em_span_ok(*s, cubes, packed) {
                    return Ok(());
                }
                cubes += u64::from(s.raw_len);
                packed += u64::from(s.blob_len);
            }
            let ok = cubes == r.route_start - r.em_start && packed == r.em_len - 4 - size;
            *ok_out = ok;
            Ok(())
        };
        crate::guard::run_ffi(err, _f)
    }
}

/// Replaces `sift_ctree_read` (`src/col/f2/scope/chunk_tree.c`).
///
/// # Safety
/// `r_ptr`, `out` (`len` bytes) must be valid pointers.
pub(crate) unsafe fn sift_rs_f2b_ctree_read(
    r_ptr: *mut CScopeChunkReader,
    mut off: u64,
    mut len: u64,
    out: *mut c_void,
) -> Result<(), sift_host::SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let r = &mut *r_ptr;
        if !range_within(off, len, r.rawlen) {
            return seg_corrupt(r, c"Scope read out of range.");
        }
        let mut dst = out.cast::<u8>();
        while len > 0 {
            let take: u64;
            if off >= r.tail_start {
                let local = (r.dict_start - r.hot_hdr_start) + (off - r.tail_start);
                take = len.min(r.rawlen - off);
                reader_hot_hdr_read(r, local, take, dst)?;
            } else if opt_blob_has(r.opt_dir, off) {
                take = opt_dir_read(r, r.opt_dir, off, len, dst)?;
            } else if opt_blob_has(r.lazy_groups, off) {
                take = opt_blob_read(
                    r,
                    SIFT_SCOPE_STREAM_LAZY_GROUPS,
                    r.lazy_groups,
                    off,
                    len,
                    dst,
                )?;
            } else if opt_blob_has(r.dset_stream, off) {
                take = opt_blob_read(r, SIFT_SCOPE_STREAM_DSET, r.dset_stream, off, len, dst)?;
            } else if off >= r.route_start {
                let route_end = if r.dset_stream.raw_len > 0 {
                    r.dset_stream.raw_off
                } else if r.lazy_groups.raw_len > 0 {
                    r.lazy_groups.raw_off
                } else if r.opt_dir.raw_len > 0 {
                    r.opt_dir.raw_off
                } else {
                    r.tail_start
                };
                if off >= route_end {
                    let mut next = r.tail_start;
                    if r.dset_stream.raw_len > 0 && r.dset_stream.raw_off > off {
                        next = next.min(r.dset_stream.raw_off);
                    }
                    if r.lazy_groups.raw_len > 0 && r.lazy_groups.raw_off > off {
                        next = next.min(r.lazy_groups.raw_off);
                    }
                    if r.opt_dir.raw_len > 0 && r.opt_dir.raw_off > off {
                        next = next.min(r.opt_dir.raw_off);
                    }
                    take = len.min(next - off);
                    ptr::write_bytes(dst, 0, take as usize);
                } else {
                    let rr = CScopePackedRange {
                        raw_off: r.route_start,
                        raw_len: route_end - r.route_start,
                        blob_off: r.hdr.reserved[0],
                        blob_len: r.hdr.reserved[1],
                    };
                    take = opt_blob_read(r, SIFT_SCOPE_STREAM_ROUTE, rr, off, len, dst)?;
                }
            } else if off >= r.em_start {
                take = len.min(r.route_start - off);
                if r.nem_spans > 0 {
                    read_em_ranges(r, off - r.em_start, take, dst)?;
                } else {
                    read_plain_aux(
                        r,
                        SIFT_SCOPE_STREAM_EM,
                        r.em_off,
                        r.em_len,
                        r.route_start - r.em_start,
                        off - r.em_start,
                        take,
                        dst,
                    )?;
                }
            } else if off >= r.dict_start {
                take = len.min(r.em_start - off);
                read_plain_aux(
                    r,
                    SIFT_SCOPE_STREAM_DICT,
                    r.dict_off,
                    r.dict_len,
                    r.em_start - r.dict_start,
                    off - r.dict_start,
                    take,
                    dst,
                )?;
            } else if off >= r.hot_hdr_start {
                take = len.min(r.dict_start - off);
                reader_hot_hdr_read(r, off - r.hot_hdr_start, take, dst)?;
            } else if opt_blob_has(r.monthmap, off) {
                take = opt_blob_read(r, SIFT_SCOPE_STREAM_MONTHMAP, r.monthmap, off, len, dst)?;
            } else if r.hdr.nchunks == 1 && {
                let ch0 = *r.chunks;
                ch0.cold_raw_len > 0 && ch0.cold_len == 0 && ch0.hot_len > 0
            } {
                let mut t = len.min(r.hot_hdr_start - off);
                if r.monthmap.raw_len > 0 && off < r.monthmap.raw_off {
                    t = t.min(r.monthmap.raw_off - off);
                }
                take = t;
                reader_compact_read(r, off, take, dst)?;
            } else if off >= r.cold_end {
                let rel_off = off - r.cold_end;
                let nchunks = usize::from(r.hdr.nchunks);
                let hstarts = slice::from_raw_parts(r.hot_start, nchunks + 1);
                let c = hstarts[1..].partition_point(|&v| v <= rel_off);
                let s0 = hstarts[c];
                let s1 = hstarts[c + 1];
                let ch = *r.chunks.add(c);
                take = len.min(s1 - rel_off);
                let pbase = r.cold_end + s0;
                reader_sub_read(
                    r,
                    SIFT_SCOPE_STREAM_HOT_BASE + (c as u32),
                    ch.hot_off,
                    u64::from(ch.hot_len),
                    u64::from(ch.hot_raw_len),
                    pbase,
                    true,
                    rel_off - s0,
                    take,
                    dst,
                )?;
            } else {
                let nchunks = usize::from(r.hdr.nchunks);
                let cstarts = slice::from_raw_parts(r.cold_start, nchunks + 1);
                let c = cstarts[1..].partition_point(|&v| v <= off);
                let c0 = cstarts[c];
                let c1 = cstarts[c + 1];
                let ch = *r.chunks.add(c);
                let mut t = len.min(c1 - off);
                if r.monthmap.raw_len > 0 && off < r.monthmap.raw_off {
                    t = t.min(r.monthmap.raw_off - off);
                }
                take = t;
                reader_sub_read(
                    r,
                    SIFT_SCOPE_STREAM_COLD_BASE + (c as u32),
                    ch.cold_off,
                    u64::from(ch.cold_len),
                    u64::from(ch.cold_raw_len),
                    c0,
                    true,
                    off - c0,
                    take,
                    dst,
                )?;
            }
            off += take;
            dst = dst.add(take as usize);
            len -= take;
        }
        Ok(())
    }
}
