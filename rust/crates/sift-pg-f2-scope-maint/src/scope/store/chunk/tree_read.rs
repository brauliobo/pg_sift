use crate::c::{sift_host_alloc, sift_host_lz4_decompress, sift_host_zstd_decompress};
use crate::scope::store::chunk::cow::CScopeHotSubKey;
use crate::scope::store::chunk::em::sift_scope_em_decode;
use crate::scope::store::chunk::pack::sift_scope_chunk_planes;
use crate::scope::store::chunk::part_pack::{SiftScopeL1ExactDeltaArgs, sift_scope_l1_exact_delta};
use crate::scope::store::chunk::tree_types::{
    CScopeChunkReader, CScopeSubChunk, SIFT_SCOPE_IDX_WIN_LEN, SIFT_SCOPE_IDX_WIN_SLOTS,
    SIFT_SCOPE_STREAM_COMPACT, SIFT_SCOPE_STREAM_EM_RANGE, SIFT_SCOPE_STREAM_HOT_HDR,
    compute_sub_key, range_within,
};
pub(crate) use crate::scope::store::pg_leaf::sift_pg_colz_require as sift_f2b_hook_colz_require;
use crate::scope::store::pg_leaf::{
    sift_f2b_hook_part_gen, sift_pg_seg_corrupt as sift_f2b_hook_cow_seg_corrupt,
};
use crate::scope::store::{CSiftScopeEntityMonthEntry, host_pfree};
use core::ffi::CStr;
use core::mem::size_of;
use core::{ptr, slice};
pub(crate) use sift_abi::format::{SIFT_CC_ALG_LZ4, SIFT_CC_ALG_ZSTD};
use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_f2_scope_store::chunk_wire::{
    SIFT_SCOPE_CHUNK_BYTES, SIFT_SCOPE_COMPACT_BYTES, SIFT_SCOPE_SUB_FLAGS,
    SIFT_SCOPE_SUB_L1_DELTA, SIFT_SCOPE_SUB_PLANES,
};
use sift_f2_wire::page::crc32c;
use sift_host::SiftError;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::host_result;
#[inline]
pub(crate) fn part_gen_of(r: &CScopeChunkReader) -> u64 {
    unsafe { sift_f2b_hook_part_gen(r.part.cast()) }
}
pub(crate) fn seg_corrupt(r: &CScopeChunkReader, msg: &CStr) -> Result<(), SiftError> {
    unsafe {
        sift_pg_base::host_result!(sift_f2b_hook_cow_seg_corrupt(
            r.rel,
            part_gen_of(r),
            msg.as_ptr()
        ))
    }
}
pub(crate) fn packed_read(
    r: &mut CScopeChunkReader,
    off: u64,
    dst: &mut [u8],
) -> Result<(), SiftError> {
    if dst.is_empty() {
        return Ok(());
    }
    unsafe {
        crate::scope::store::pg_leaf::ctree_packed_read(
            core::ptr::from_mut(r).cast(),
            off,
            dst.len() as u64,
            dst.as_mut_ptr().cast(),
        )
    }
}
pub(crate) fn cx_alloc(cx: *mut HostMemCtx, bytes: usize) -> Result<*mut u8, SiftError> {
    let mut eb = SiftErrBuf::default();
    let p = unsafe { sift_host_alloc(cx, ptr::null_mut(), bytes.max(1), 8, false, &mut eb) };
    if p.is_null() {
        return Err(SiftError::from_err_buf(SiftStatus::ErrOom, &eb));
    }
    Ok(p.cast::<u8>())
}
fn hot_copy(
    key: &CScopeHotSubKey,
    off: u32,
    len: u32,
    expect_total: u32,
    dst: *mut u8,
) -> Result<bool, SiftError> {
    Ok(unsafe {
        crate::scope::store::hot_cache::sift_scope_hot_sub_copy(key, off, len, expect_total, dst)
    })
}
pub(crate) fn hot_put(key: &CScopeHotSubKey, relhash: u32, raw: &[u8]) -> Result<bool, SiftError> {
    let len = raw.len() as u32;
    sift_pg_base::guard::result_out(false, |ok| unsafe {
        crate::scope::store::hot_cache::sift_rs_f2b_hot_sub_put(key, relhash, raw.as_ptr(), len, ok)
    })
}
#[inline]
pub(crate) fn scope_sub_is_reused(r: &CScopeChunkReader, key: &CScopeHotSubKey) -> bool {
    let pgen = part_gen_of(r);
    if !r.cow.is_null() {
        key.chunk_gen != pgen
    } else {
        key.chunk_gen < pgen
    }
}
pub(crate) fn reader_cached(
    r: &CScopeChunkReader,
    key: &CScopeHotSubKey,
    off: u32,
    len: u32,
    total: u32,
    dst: *mut u8,
    reused: bool,
) -> Result<bool, SiftError> {
    let hit = if r.verify {
        false
    } else {
        hot_copy(key, off, len, total, dst)?
    };
    #[cfg(feature = "testing")]
    if !r.verify && reused {
        unsafe {
            let st = crate::scope::store::chunk::tree_types::sift_f2_scope_chunk_stats.as_ptr();
            if hit {
                (*st).reused_hot_hits += 1;
            } else {
                (*st).reused_hot_misses += 1;
            }
        }
    }
    let _ = reused;
    Ok(hit)
}
pub(crate) fn reader_hot_hdr_read(
    r: &mut CScopeChunkReader,
    local: u64,
    len: u64,
    dst: *mut u8,
) -> Result<(), SiftError> {
    unsafe {
        let raw_len = r.hdr.hot_hdr_raw_len;
        if !range_within(local, len, u64::from(raw_len)) {
            return seg_corrupt(r, c"Scope hot header read out of range.");
        }
        if len == 0 {
            return Ok(());
        }
        if !r.hot_hdr_raw.is_null() {
            ptr::copy_nonoverlapping(r.hot_hdr_raw.add(local as usize), dst, len as usize);
            return Ok(());
        }
        let key = compute_sub_key(
            r,
            part_gen_of(r),
            u64::from(r.hdr.hot_hdr_off),
            u64::from(r.hdr.hot_hdr_len),
            SIFT_SCOPE_STREAM_HOT_HDR,
            r.hdr.hot_hdr_crc,
        );
        if !r.verify {
            let buf = cx_alloc(r.cx, raw_len as usize)?;
            if hot_copy(&key, 0, raw_len, raw_len, buf)? {
                r.hot_hdr_raw = buf;
                ptr::copy_nonoverlapping(buf.add(local as usize), dst, len as usize);
                return Ok(());
            }
            host_pfree(buf);
        }
        let mut raw = vec![0u8; (raw_len as usize).max(1)];
        if r.hdr.hot_hdr_len == raw_len {
            packed_read(
                r,
                u64::from(r.hdr.hot_hdr_off),
                &mut raw[..raw_len as usize],
            )?;
        } else {
            let mut packed = vec![0u8; r.hdr.hot_hdr_len as usize];
            packed_read(r, u64::from(r.hdr.hot_hdr_off), &mut packed)?;
            let mut eb = SiftErrBuf::default();
            host_result!(sift_f2b_hook_colz_require(
                i32::from(SIFT_CC_ALG_LZ4),
                c"scope hot header".as_ptr()
            ))?;
            crate::try_status!(
            sift_host_lz4_decompress(
                packed.as_ptr(),
                packed.len(),
                raw.as_mut_ptr(),
                raw_len as usize,
                &mut eb,
            )
         => seg_corrupt(r, c"Invalid compressed scope hot header."));
            #[cfg(feature = "testing")]
            {
                (*crate::scope::store::chunk::tree_types::sift_f2_scope_chunk_stats.as_ptr())
                    .decompressed_bytes += i64::from(raw_len);
            }
        }
        if r.hdr.hot_hdr_crc != crc32c(&raw[..raw_len as usize]) {
            return seg_corrupt(r, c"Scope hot header checksum mismatch.");
        }
        ptr::copy_nonoverlapping(raw.as_ptr().add(local as usize), dst, len as usize);
        let cached = !r.verify && !r.no_put && hot_put(&key, r.relhash, &raw[..raw_len as usize])?;
        if !cached {
            let buf = cx_alloc(r.cx, (raw_len as usize).max(1))?;
            if raw_len > 0 {
                ptr::copy_nonoverlapping(raw.as_ptr(), buf, raw_len as usize);
            }
            r.hot_hdr_raw = buf;
        }
        Ok(())
    }
}
fn reader_sub_entry(
    r: &mut CScopeChunkReader,
    stream_id: u32,
    blob_off: u64,
    blob_len: u64,
    stream_raw_len: u64,
    sub_idx: u32,
) -> Result<CScopeSubChunk, SiftError> {
    unsafe {
        let want_nsub = stream_raw_len.div_ceil(SIFT_SCOPE_CHUNK_BYTES as u64);
        if u64::from(sub_idx) >= want_nsub {
            seg_corrupt(r, c"Scope sub-chunk index out of range.")?;
        }
        let win_first =
            (sub_idx / (SIFT_SCOPE_IDX_WIN_LEN as u32)) * (SIFT_SCOPE_IDX_WIN_LEN as u32);
        let mut victim_idx = 0usize;
        for i in 0..SIFT_SCOPE_IDX_WIN_SLOTS {
            let w = &r.idx_win[i];
            if w.count > 0 && w.stream_id == stream_id && w.first_idx == win_first {
                r.idx_clock += 1;
                r.idx_win[i].used = r.idx_clock;
                return Ok(r.idx_win[i].entries[(sub_idx - win_first) as usize]);
            }
            if w.used < r.idx_win[victim_idx].used {
                victim_idx = i;
            }
        }
        let sub_sz = size_of::<CScopeSubChunk>() as u64;
        if blob_len < 4 || blob_len - 4 < want_nsub * sub_sz {
            seg_corrupt(r, c"Truncated scope sub-chunk index.")?;
        }
        let cnt = (SIFT_SCOPE_IDX_WIN_LEN as u64).min(want_nsub - u64::from(win_first)) as u32;
        let nsub: u32;
        let mut entries = [CScopeSubChunk::default(); SIFT_SCOPE_IDX_WIN_LEN];
        if win_first == 0 {
            let rlen = 4 + (cnt as usize) * size_of::<CScopeSubChunk>();
            let mut buf = vec![0u8; rlen];
            packed_read(r, blob_off, &mut buf)?;
            nsub = u32::from_le_bytes([buf[0], buf[1], buf[2], buf[3]]);
            if u64::from(nsub) != want_nsub {
                seg_corrupt(r, c"Invalid scope sub-chunk count.")?;
            }
            ptr::copy_nonoverlapping(
                buf.as_ptr().add(4),
                entries.as_mut_ptr().cast::<u8>(),
                (cnt as usize) * size_of::<CScopeSubChunk>(),
            );
        } else {
            let mut nb = [0u8; 4];
            packed_read(r, blob_off, &mut nb)?;
            nsub = u32::from_le_bytes(nb);
            if u64::from(nsub) != want_nsub {
                seg_corrupt(r, c"Invalid scope sub-chunk count.")?;
            }
            let ebytes = (cnt as usize) * size_of::<CScopeSubChunk>();
            let eslice = slice::from_raw_parts_mut(entries.as_mut_ptr().cast::<u8>(), ebytes);
            packed_read(r, blob_off + 4 + u64::from(win_first) * sub_sz, eslice)?;
        }
        r.idx_clock += 1;
        let v = &mut r.idx_win[victim_idx];
        v.stream_id = stream_id;
        v.first_idx = win_first;
        v.count = cnt;
        v.nsub = nsub;
        v.used = r.idx_clock;
        v.entries[..cnt as usize].copy_from_slice(&entries[..cnt as usize]);
        Ok(v.entries[(sub_idx - win_first) as usize])
    }
}
fn lru_keep(
    r: &mut CScopeChunkReader,
    victim_idx: usize,
    stream_id: u32,
    sub_idx: u32,
    raw: &[u8],
) -> Result<(), SiftError> {
    unsafe {
        let len = raw.len() as u32;
        let slot_bytes = r.lru[victim_idx].bytes;
        let slot_len = r.lru[victim_idx].len;
        let mut dst_ptr = slot_bytes;
        if !dst_ptr.is_null() && slot_len != len {
            host_pfree(dst_ptr);
            dst_ptr = ptr::null_mut();
        }
        if dst_ptr.is_null() {
            dst_ptr = cx_alloc(r.cx, raw.len().max(1))?;
        }
        sift_pg_base::guard::write_slice(dst_ptr, raw.as_ref());
        r.lru_clock += 1;
        let slot = &mut r.lru[victim_idx];
        slot.bytes = dst_ptr;
        slot.stream_id = stream_id;
        slot.sub_idx = sub_idx;
        slot.len = len;
        slot.used = r.lru_clock;
        Ok(())
    }
}
fn lru_try_read(
    r: &mut CScopeChunkReader,
    stream_id: u32,
    sub_idx: u32,
    in_sub: u32,
    take: u64,
    sub_raw_len: u32,
    dst: *mut u8,
) -> (bool, usize) {
    let nlru = (r.nlru as usize).min(r.lru.len());
    let mut victim = 0usize;
    for s in 0..nlru {
        let sl = &r.lru[s];
        if sl.used != 0
            && sl.stream_id == stream_id
            && sl.sub_idx == sub_idx
            && sl.len == sub_raw_len
        {
            r.lru_clock += 1;
            r.lru[s].used = r.lru_clock;
            unsafe {
                ptr::copy_nonoverlapping(r.lru[s].bytes.add(in_sub as usize), dst, take as usize)
            };
            return (true, victim);
        }
        if sl.used < r.lru[victim].used {
            victim = s;
        }
    }
    (false, victim)
}
struct DecodeSubRawArgs<'a0, 'a1, 'a2, 'a3, 'a4, 'a5> {
    r: &'a0 mut CScopeChunkReader,
    blob_off: u64,
    sub: CScopeSubChunk,
    raw_len: u32,
    plane_off: u64,
    reused: bool,
    label: &'a1 core::ffi::CStr,
    corrupt_comp: &'a2 core::ffi::CStr,
    corrupt_plane: &'a3 core::ffi::CStr,
    corrupt_l1: &'a4 core::ffi::CStr,
    corrupt_crc: &'a5 core::ffi::CStr,
}
fn decode_sub_raw(
    DecodeSubRawArgs {
        r,
        blob_off,
        sub,
        raw_len,
        plane_off,
        reused,
        label,
        corrupt_comp,
        corrupt_plane,
        corrupt_l1,
        corrupt_crc,
    }: DecodeSubRawArgs<'_, '_, '_, '_, '_, '_>,
) -> Result<Vec<u8>, SiftError> {
    unsafe {
        let packed_len = sub.len & !SIFT_SCOPE_SUB_FLAGS;
        let transposed = (sub.len & SIFT_SCOPE_SUB_PLANES) != 0;
        let l1_delta = (sub.len & SIFT_SCOPE_SUB_L1_DELTA) != 0;
        let mut raw = vec![0u8; raw_len as usize];
        if packed_len == raw_len {
            packed_read(r, blob_off + sub.off, &mut raw)?;
        } else {
            let mut packed = vec![0u8; packed_len as usize];
            packed_read(r, blob_off + sub.off, &mut packed)?;
            crate::scope::store::call_eb(|eb| {
                sift_f2b_hook_colz_require(i32::from(SIFT_CC_ALG_ZSTD), label.as_ptr(), eb)
            })?;
            let mut eb = SiftErrBuf::default();
            let dst_st = sift_host_zstd_decompress(
                packed.as_ptr(),
                packed.len(),
                raw.as_mut_ptr(),
                raw.len(),
                &mut eb,
            );
            if dst_st != SiftStatus::Ok {
                seg_corrupt(r, corrupt_comp)?;
                return Ok(Vec::new());
            }
            #[cfg(feature = "testing")]
            {
                let st = crate::scope::store::chunk::tree_types::sift_f2_scope_chunk_stats.as_ptr();
                (*st).decompressed_bytes += i64::from(raw_len);
                if reused && !r.verify {
                    (*st).reused_decompressed_bytes += i64::from(raw_len);
                }
            }
            #[cfg(not(feature = "testing"))]
            let _ = reused;
            if transposed {
                let planes = raw.clone();
                let ok = sift_scope_chunk_planes(
                    raw.as_mut_ptr(),
                    planes.as_ptr(),
                    plane_off,
                    raw_len,
                    opt_slice(r.spans.as_ptr(), r.nspans as usize),
                    r.nspans,
                    false,
                );
                if !ok {
                    seg_corrupt(r, corrupt_plane)?;
                    return Ok(Vec::new());
                }
            }
            if l1_delta {
                let ok = sift_scope_l1_exact_delta(SiftScopeL1ExactDeltaArgs {
                    to: raw.as_mut_ptr(),
                    from: raw.as_ptr(),
                    off: plane_off,
                    len: raw_len,
                    cold_end: r.cold_end,
                    spans_ptr: opt_slice(r.spans.as_ptr(), r.nspans as usize),
                    nspans: r.nspans,
                    put: false,
                });
                if !ok {
                    seg_corrupt(r, corrupt_l1)?;
                    return Ok(Vec::new());
                }
            }
        }
        if sub.crc != crc32c(&raw) {
            seg_corrupt(r, corrupt_crc)?;
            return Ok(Vec::new());
        }
        Ok(raw)
    }
}
pub(crate) struct ReaderSubReadArgs {
    pub(crate) use_planes: bool,
    pub(crate) local: u64,
    pub(crate) len: u64,
    pub(crate) dst: *mut u8,
}
impl ReaderSubReadArgs {
    #[inline(always)]
    pub(crate) fn new(use_planes: bool, local: u64, len: u64, dst: *mut u8) -> Self {
        Self {
            use_planes,
            local,
            len,
            dst,
        }
    }
}

pub(crate) fn reader_sub_read(
    r: &mut CScopeChunkReader,
    stream_id: u32,
    blob_off: u64,
    blob_len: u64,
    stream_raw_len: u64,
    plane_base_off: u64,
    ReaderSubReadArgs {
        use_planes,
        mut local,
        mut len,
        mut dst,
    }: ReaderSubReadArgs,
) -> Result<(), SiftError> {
    unsafe {
        if len == 0 || stream_raw_len == 0 {
            return Ok(());
        }
        let chunk_b = SIFT_SCOPE_CHUNK_BYTES as u64;
        while len > 0 {
            let sub_idx = (local / chunk_b) as u32;
            let in_sub = (local % chunk_b) as u32;
            let take = len.min(chunk_b - u64::from(in_sub));
            let sub_raw_len = chunk_b.min(stream_raw_len - u64::from(sub_idx) * chunk_b) as u32;
            let key = compute_sub_key(r, part_gen_of(r), blob_off, blob_len, stream_id, sub_idx);
            let reused = scope_sub_is_reused(r, &key);
            if !reader_cached(r, &key, in_sub, take as u32, sub_raw_len, dst, reused)? {
                let (hit, victim_idx) =
                    lru_try_read(r, stream_id, sub_idx, in_sub, take, sub_raw_len, dst);
                if !hit {
                    let sub = reader_sub_entry(
                        r,
                        stream_id,
                        blob_off,
                        blob_len,
                        stream_raw_len,
                        sub_idx,
                    )?;
                    let packed_len = sub.len & !SIFT_SCOPE_SUB_FLAGS;
                    let transposed = (sub.len & SIFT_SCOPE_SUB_PLANES) != 0;
                    let l1_delta = (sub.len & SIFT_SCOPE_SUB_L1_DELTA) != 0;
                    if sub.off > blob_len
                        || packed_len == 0
                        || packed_len > sub_raw_len
                        || u64::from(packed_len) > blob_len - sub.off
                        || ((transposed || l1_delta) && (packed_len == sub_raw_len || !use_planes))
                    {
                        return seg_corrupt(r, c"Invalid scope sub-chunk entry.");
                    }
                    let raw = decode_sub_raw(DecodeSubRawArgs {
                        r,
                        blob_off,
                        sub,
                        raw_len: sub_raw_len,
                        plane_off: plane_base_off + u64::from(sub_idx) * chunk_b,
                        reused,
                        label: c"scope sub-chunk",
                        corrupt_comp: c"Invalid compressed scope sub-chunk.",
                        corrupt_plane: c"Invalid scope sub-chunk plane layout.",
                        corrupt_l1: c"Invalid scope sub-chunk L1 delta layout.",
                        corrupt_crc: c"Scope sub-chunk checksum mismatch.",
                    })?;
                    ptr::copy_nonoverlapping(raw.as_ptr().add(in_sub as usize), dst, take as usize);
                    let stored = !r.verify && !r.no_put && hot_put(&key, r.relhash, &raw)?;
                    if !stored {
                        lru_keep(r, victim_idx, stream_id, sub_idx, &raw)?;
                    }
                }
            }
            local += take;
            dst = dst.add(take as usize);
            len -= take;
        }
        Ok(())
    }
}
pub(crate) fn reader_compact_read(
    r: &mut CScopeChunkReader,
    mut local: u64,
    mut len: u64,
    mut dst: *mut u8,
) -> Result<(), SiftError> {
    unsafe {
        let (ch, total_raw) = (*r.chunks, r.hot_hdr_start);
        if len == 0 || total_raw == 0 {
            return Ok(());
        }
        if total_raw > SIFT_SCOPE_COMPACT_BYTES as u64
            || u64::from(ch.cold_raw_len) + u64::from(ch.hot_raw_len) != total_raw
        {
            return seg_corrupt(r, c"Invalid compact scope body size.");
        }
        let chunk_b = SIFT_SCOPE_CHUNK_BYTES as u64;
        while len > 0 {
            let sub_idx = (local / chunk_b) as u32;
            let in_sub = (local % chunk_b) as u32;
            let take = len.min(chunk_b - u64::from(in_sub));
            let sub_raw_len = chunk_b.min(total_raw - u64::from(sub_idx) * chunk_b) as u32;
            let key = compute_sub_key(
                r,
                part_gen_of(r),
                ch.hot_off,
                u64::from(ch.hot_len),
                SIFT_SCOPE_STREAM_COMPACT,
                sub_idx,
            );
            let reused = scope_sub_is_reused(r, &key);
            if !reader_cached(r, &key, in_sub, take as u32, sub_raw_len, dst, reused)? {
                let (hit, _) = lru_try_read(
                    r,
                    SIFT_SCOPE_STREAM_COMPACT,
                    sub_idx,
                    in_sub,
                    take,
                    sub_raw_len,
                    dst,
                );
                if !hit {
                    let hdr_sz = 4 + size_of::<CScopeSubChunk>();
                    if (ch.hot_len as usize) < hdr_sz {
                        return seg_corrupt(r, c"Truncated compact scope blob.");
                    }
                    let mut hbuf = [0u8; 20];
                    packed_read(r, ch.hot_off, &mut hbuf)?;
                    let nsub = u32::from_le_bytes([hbuf[0], hbuf[1], hbuf[2], hbuf[3]]);
                    let sub = CScopeSubChunk {
                        off: u64::from_le_bytes(hbuf[4..12].try_into().unwrap_or([0; 8])),
                        len: u32::from_le_bytes([hbuf[12], hbuf[13], hbuf[14], hbuf[15]]),
                        crc: u32::from_le_bytes([hbuf[16], hbuf[17], hbuf[18], hbuf[19]]),
                    };
                    let packed_len = sub.len & !SIFT_SCOPE_SUB_FLAGS;
                    let transposed = (sub.len & SIFT_SCOPE_SUB_PLANES) != 0;
                    let l1_delta = (sub.len & SIFT_SCOPE_SUB_L1_DELTA) != 0;
                    if nsub != 1
                        || sub.off > u64::from(ch.hot_len)
                        || packed_len == 0
                        || u64::from(packed_len) > total_raw
                        || u64::from(packed_len) > u64::from(ch.hot_len) - sub.off
                        || ((transposed || l1_delta) && u64::from(packed_len) == total_raw)
                    {
                        return seg_corrupt(r, c"Invalid compact scope sub-chunk.");
                    }
                    let raw = decode_sub_raw(DecodeSubRawArgs {
                        r,
                        blob_off: ch.hot_off,
                        sub,
                        raw_len: total_raw as u32,
                        plane_off: 0,
                        reused: false,
                        label: c"compact scope blob",
                        corrupt_comp: c"Invalid compressed compact scope blob.",
                        corrupt_plane: c"Invalid compact scope plane layout.",
                        corrupt_l1: c"Invalid compact scope L1 delta layout.",
                        corrupt_crc: c"Compact scope checksum mismatch.",
                    })?;
                    ptr::copy_nonoverlapping(raw.as_ptr().add(local as usize), dst, len as usize);
                    let mut si = 0u32;
                    while u64::from(si) * chunk_b < total_raw {
                        let soff = u64::from(si) * chunk_b;
                        let slen = chunk_b.min(total_raw - soff) as usize;
                        let skey = compute_sub_key(
                            r,
                            part_gen_of(r),
                            ch.hot_off,
                            u64::from(ch.hot_len),
                            SIFT_SCOPE_STREAM_COMPACT,
                            si,
                        );
                        let stored = !r.verify
                            && !r.no_put
                            && hot_put(
                                &skey,
                                r.relhash,
                                &raw[soff as usize..soff as usize + slen],
                            )?;
                        if !stored {
                            let nlru = (r.nlru as usize).min(r.lru.len());
                            let mut vidx = 0usize;
                            for s in 0..nlru {
                                if r.lru[s].used < r.lru[vidx].used {
                                    vidx = s;
                                }
                            }
                            lru_keep(
                                r,
                                vidx,
                                SIFT_SCOPE_STREAM_COMPACT,
                                si,
                                &raw[soff as usize..soff as usize + slen],
                            )?;
                        }
                        si += 1;
                    }
                    return Ok(());
                }
            }
            local += take;
            dst = dst.add(take as usize);
            len -= take;
        }
        Ok(())
    }
}
pub(crate) fn read_em_ranges(
    r: &mut CScopeChunkReader,
    mut off: u64,
    mut len: u64,
    mut dst: *mut u8,
) -> Result<(), SiftError> {
    unsafe {
        let n = r.nem_spans as usize;
        let em_spans = slice::from_raw_parts(r.em_spans, n);
        let lo = em_spans.partition_point(|s| s.raw_off + u64::from(s.raw_len) <= off);
        let mut i = lo;
        while len > 0 {
            let s = *r.em_spans.add(i);
            let local = (off - s.raw_off) as u32;
            let take = len.min(u64::from(s.raw_len - local));
            if s.entries != 0 {
                if r.em_cached != i as u32 {
                    let mut encoded = vec![0u8; s.encoded_len as usize];
                    let em_off = r.em_off;
                    reader_sub_read(
                        r,
                        SIFT_SCOPE_STREAM_EM_RANGE + (i as u32),
                        em_off + s.blob_off,
                        u64::from(s.blob_len),
                        u64::from(s.encoded_len),
                        0,
                        ReaderSubReadArgs {
                            use_planes: false,
                            local: 0,
                            len: u64::from(s.encoded_len),
                            dst: encoded.as_mut_ptr(),
                        },
                    )?;
                    if r.em_entries.is_null() {
                        r.em_entries = cx_alloc(r.cx, SIFT_SCOPE_CHUNK_BYTES)?;
                    }
                    let ok = sift_scope_em_decode(
                        &s,
                        encoded.as_ptr(),
                        r.em_entries.cast::<CSiftScopeEntityMonthEntry>(),
                    );
                    if !ok {
                        return seg_corrupt(r, c"Invalid entity-month chunk entries.");
                    }
                    r.em_cached = i as u32;
                }
                ptr::copy_nonoverlapping(r.em_entries.add(local as usize), dst, take as usize);
            } else {
                let em_off = r.em_off;
                reader_sub_read(
                    r,
                    SIFT_SCOPE_STREAM_EM_RANGE + (i as u32),
                    em_off + s.blob_off,
                    u64::from(s.blob_len),
                    u64::from(s.raw_len),
                    0,
                    ReaderSubReadArgs {
                        use_planes: false,
                        local: u64::from(local),
                        len: take,
                        dst,
                    },
                )?;
            }
            off += take;
            dst = dst.add(take as usize);
            len -= take;
            i += 1;
        }
        Ok(())
    }
}
