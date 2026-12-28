use crate::c::{sift_host_colz_available, sift_host_colz_bound, sift_host_zstd_compress};
use crate::f2::consts::L1_NODE_SIZE;
use crate::f2::consts::{L2_ROOT_SIZE, SIFT_L1_HAS_BLOOM};
use crate::host::sift_colz_compress;
use crate::scope::store::chunk::cow::sift_scope_cow_has_range;
use crate::scope::store::chunk::part::sift_rs_f2b_chunk_key_bound;
use crate::scope::store::chunk::part_plan::{
    CScopeKeyLayout, CScopeStreamSeg, sift_f2b_hook_preserve_check,
};
use crate::scope::store::chunk::planes_io::{le_u32, le_u64, sift_f2b_hook_write_meta};
use crate::scope::store::impact_members::CScopeKeyRangeChunk;
use crate::scope::store::{
    CScopePlaneSpan, CSiftScopeSection, MAX_ALLOC_SIZE, SEC_SCOPE_COW_CHUNK, SIFT_SCOPE_EXTENT_BIT,
    SIFT_SEC_FOOTER_OFF64, host_palloc,
};
use core::ffi::c_void;
use core::mem::size_of;
use core::{ptr, slice};
use sift_abi::format::{SIFT_CC_ALG_LZ4, SIFT_CC_ALG_ZSTD};
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_scope_store::chunk_wire::{
    SIFT_SCOPE_CHUNK_BYTES, SIFT_SCOPE_CTREE_MAX_CHUNKS, SIFT_SCOPE_OPT_RAW_BIT,
    SIFT_SCOPE_OPT_VAR_BIT,
};
use sift_f2_wire::page::crc32c;
use sift_host::SiftError;
use sift_pg_base::host_result;
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CScopeOptSubEntry {
    pub raw_off: u64,
    pub blob_off: u64,
    pub raw_len: u32,
    pub comp_len: u32,
    pub crc: u32,
    pub pad: u32,
}
use crate::scope::store::pg_leaf::{
    sift_f2b_hook_ctree_reuse_meta, sift_f2b_hook_pool_refs,
    sift_pg_stringinfo_init_set as sift_f2b_hook_stringinfo_init_set,
};
pub(crate) use crate::scope::store::pg_leaf::{
    sift_f2b_hook_ctree_route_opt_info, sift_f2b_hook_write_mark,
};
#[derive(Debug)]
pub struct SiftScopeL1ExactDeltaArgs<'a0> {
    pub to: *mut u8,
    pub from: *const u8,
    pub off: u64,
    pub len: u32,
    pub cold_end: u64,
    pub spans_ptr: &'a0 [CScopePlaneSpan],
    pub nspans: u32,
    pub put: bool,
}
pub unsafe fn sift_scope_l1_exact_delta(
    SiftScopeL1ExactDeltaArgs {
        to,
        from,
        off,
        len,
        cold_end,
        spans_ptr,
        nspans,
        put,
    }: SiftScopeL1ExactDeltaArgs<'_>,
) -> bool {
    unsafe {
        if to.is_null() || from.is_null() || spans_ptr.is_empty() || nspans == 0 {
            return false;
        }
        let spans = spans_ptr;
        let Some(l1_span) = spans
            .iter()
            .find(|s| s.width == L1_NODE_SIZE && u64::from(s.off) < cold_end)
        else {
            return false;
        };
        if l1_span.nrec == 0 {
            return false;
        }
        let span_off = u64::from(l1_span.off);
        let footer_off = span_off + u64::from(l1_span.nrec) * (L1_NODE_SIZE as u64);
        if span_off < off || footer_off + 16 > off + u64::from(len) {
            return false;
        }
        let from_slice = slice::from_raw_parts(from, len as usize);
        let fpos = (footer_off - off) as usize;
        let footer_nrec = le_u32(from_slice, fpos);
        let footer_flags = le_u32(from_slice, fpos + 4);
        let pool_len = le_u64(from_slice, fpos + 8);
        let padded_pool = (pool_len + 7) & !7;
        if footer_nrec != l1_span.nrec || (footer_flags & SIFT_SEC_FOOTER_OFF64) != 0 {
            return false;
        }
        let Some(l1_off) = span_off.checked_sub(padded_pool) else {
            return false;
        };
        if pool_len > span_off || l1_off < off {
            return false;
        }
        let mut moved = false;
        let mut tmp: Vec<u64> = Vec::new();
        for r in 0..l1_span.nrec {
            let nd_pos = (span_off - off) as usize + (r as usize) * L1_NODE_SIZE as usize;
            let nd_flags = le_u32(from_slice, nd_pos + 12);
            let bloom_off = le_u32(from_slice, nd_pos + 64);
            let bloom_len = le_u32(from_slice, nd_pos + 68);
            if bloom_len == 0 || (nd_flags & SIFT_L1_HAS_BLOOM) != 0 || (bloom_len & 7) != 0 {
                continue;
            }
            let nm = (bloom_len / 8) as usize;
            if nm <= 1 || u64::from(bloom_off) + u64::from(bloom_len) > pool_len {
                continue;
            }
            if !moved {
                if !ptr::eq(to, from) {
                    ptr::copy_nonoverlapping(from, to, len as usize);
                }
                moved = true;
            }
            let at = (l1_off + u64::from(bloom_off) - off) as usize;
            tmp.clear();
            tmp.resize(nm, 0);
            let to_slice = slice::from_raw_parts_mut(to, len as usize);
            if put {
                let mut prev = 0u64;
                for (j, slot) in tmp.iter_mut().enumerate() {
                    let v = {
                        let p = from.add(at + j * 8);
                        u64::from_le_bytes(*p.cast::<[u8; 8]>())
                    };
                    *slot = v.wrapping_sub(prev);
                    prev = v;
                }
                for (j, &val) in tmp.iter().enumerate() {
                    let bytes = val.to_le_bytes();
                    for (b, &byte) in bytes.iter().enumerate() {
                        to_slice[at + b * nm + j] = byte;
                    }
                }
            } else {
                for (j, slot) in tmp.iter_mut().enumerate() {
                    let mut bytes = [0u8; 8];
                    for (b, dst) in bytes.iter_mut().enumerate() {
                        *dst = *from.add(at + b * nm + j);
                    }
                    *slot = u64::from_le_bytes(bytes);
                }
                let mut acc = 0u64;
                for (j, &delta) in tmp.iter().enumerate() {
                    acc = acc.wrapping_add(delta);
                    to_slice[at + j * 8..at + (j + 1) * 8].copy_from_slice(&acc.to_le_bytes());
                }
            }
        }
        moved
    }
}
pub(crate) unsafe fn sift_rs_f2b_lz4_pack(
    raw: *const u8,
    len: u64,
    out: *mut c_void,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        if len >= MAX_ALLOC_SIZE as u64 {
            return Err(SiftError::limit(
                "scope summary hot header exceeds size limit",
                "Use fewer keys per member or cluster the scope.",
            ));
        }
        let len_usize = len as usize;
        let has_lz4 = len_usize > 0 && sift_host_colz_available(SIFT_CC_ALG_LZ4);
        let mut packed: Vec<u8> = Vec::new();
        let mut clen = 0usize;
        if has_lz4 {
            let cap = sift_host_colz_bound(SIFT_CC_ALG_LZ4, len_usize);
            if cap > 0 && cap <= MAX_ALLOC_SIZE {
                packed.resize(cap, 0);
                clen = sift_colz_compress(
                    i32::from(SIFT_CC_ALG_LZ4),
                    9,
                    raw.cast(),
                    len_usize,
                    packed.as_mut_ptr().cast(),
                    cap,
                );
            }
        }
        let (src_ptr, src_len) = if clen > 0 && clen < len_usize {
            (packed.as_ptr(), clen as i32)
        } else {
            (raw, len_usize as i32)
        };
        host_result!(sift_f2b_hook_stringinfo_init_set(out, src_ptr, src_len))
    }
}
pub(crate) struct SiftScopeChunkNextReusableKeysArgs<'a0, 'a1, 'a2, 'a3, 'a4> {
    pub(crate) obj: *const CSiftScopeSection,
    pub(crate) old: *const c_void,
    pub(crate) hot: bool,
    pub(crate) ref_i: &'a0 mut u32,
    pub(crate) chunk_k: &'a1 mut u16,
    pub(crate) selected: *const bool,
    pub(crate) cursor: u64,
    pub(crate) limit: u64,
    pub(crate) skip_empty: bool,
    pub(crate) k_out: &'a2 mut u16,
    pub(crate) len_out: &'a3 mut u64,
    pub(crate) dst_out: &'a4 mut u64,
    pub(crate) key_first_out: *mut u32,
    pub(crate) key_count_out: *mut u32,
}
pub(crate) unsafe fn sift_scope_chunk_next_reusable_keys(
    SiftScopeChunkNextReusableKeysArgs {
        obj,
        old,
        hot,
        ref_i,
        chunk_k,
        selected,
        cursor,
        limit,
        skip_empty,
        k_out,
        len_out,
        dst_out,
        key_first_out,
        key_count_out,
    }: SiftScopeChunkNextReusableKeysArgs<'_, '_, '_, '_, '_>,
) -> bool {
    unsafe {
        let (mut refs_raw, mut nrefs, mut start_ptr) = (ptr::null(), 0u32, ptr::null());
        let (mut nchunks, mut base, mut chunks_ptr) = (0u16, 0u64, ptr::null());
        let mut cow_ptr = ptr::null();
        sift_f2b_hook_pool_refs(&*obj, &mut refs_raw, &mut nrefs);
        sift_f2b_hook_ctree_reuse_meta(
            old.cast(),
            hot,
            &mut start_ptr,
            &mut nchunks,
            &mut base,
            &mut chunks_ptr,
            &mut cow_ptr,
        );
        if start_ptr.is_null() || chunks_ptr.is_null() {
            return false;
        }
        let (starts, chunks, obj_off) = (
            slice::from_raw_parts(start_ptr, usize::from(nchunks) + 1),
            slice::from_raw_parts(chunks_ptr, usize::from(nchunks)),
            (*obj).off,
        );
        let (ri, ck) = (&mut *ref_i, &mut *chunk_k);
        while *ri < nrefs {
            let rbytes = slice::from_raw_parts(refs_raw.add((*ri as usize) * 64), 64);
            let r_off = le_u64(rbytes, 0);
            let r_len = le_u64(rbytes, 8);
            let r_src_off = le_u64(rbytes, 40);
            if *ck == u16::MAX {
                let want = r_src_off.max(base) - base;
                let pos = starts[..usize::from(nchunks)].partition_point(|&v| v < want);
                *ck = pos as u16;
            }
            while *ck < nchunks && base + starts[usize::from(*ck) + 1] <= r_src_off + r_len {
                let k = *ck;
                *ck += 1;
                let was = &chunks[usize::from(k)];
                let src = base + starts[usize::from(k)];
                let len = starts[usize::from(k) + 1] - starts[usize::from(k)];
                let dst = r_off + (src - r_src_off) - obj_off;
                let packed = if hot { was.hot_off } else { was.cold_off };
                let packed_len = if hot { was.hot_len } else { was.cold_len };
                let is_sel = *selected.add(usize::from(k));
                if is_sel || (skip_empty && len == 0) || dst < cursor || dst + len > limit {
                    continue;
                }
                let cow_ok = !cow_ptr.is_null() && packed_len > 0 && {
                    sift_scope_cow_has_range(
                        cow_ptr,
                        packed,
                        u64::from(packed_len),
                        SEC_SCOPE_COW_CHUNK,
                    )
                };
                let has_cow = (packed & SIFT_SCOPE_EXTENT_BIT) != 0 || cow_ok;
                if !has_cow {
                    continue;
                }
                *k_out = k;
                *len_out = len;
                *dst_out = dst;
                sift_pg_base::guard::write_opt(key_first_out, was.key_first);
                sift_pg_base::guard::write_opt(key_count_out, was.key_count);
                return true;
            }
            *ri += 1;
            *ck = u16::MAX;
        }
        false
    }
}
pub(crate) struct SiftRsF2bOptPrepareSubArgs<'a0, 'a1, 'a2> {
    pub(crate) out: *mut crate::cube::abi::SiftScopeWriteC,
    pub(crate) base_off: u64,
    pub(crate) ent: *mut CScopeOptSubEntry,
    pub(crate) raw_obj: *const CSiftScopeSection,
    pub(crate) raw_off: u64,
    pub(crate) raw_buf: &'a0 mut *mut u8,
    pub(crate) raw_cap: &'a1 mut usize,
    pub(crate) crc_out: &'a2 mut u32,
}
pub(crate) unsafe fn sift_rs_f2b_opt_prepare_sub(
    SiftRsF2bOptPrepareSubArgs {
        out,
        base_off,
        ent,
        raw_obj,
        raw_off,
        raw_buf,
        raw_cap,
        crc_out,
    }: SiftRsF2bOptPrepareSubArgs<'_, '_, '_>,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let (e, cap_ref, buf_ref) = (&mut *ent, &mut *raw_cap, &mut *raw_buf);
        let rlen = e.raw_len as usize;
        crate::scope::store::host_grow_buf(ptr::null_mut(), buf_ref, cap_ref, rlen)?;
        crate::scope::store::read_section_into(
            raw_obj,
            raw_off,
            rlen as u64,
            (*buf_ref).cast::<c_void>(),
        )?;
        let raw_slice = slice::from_raw_parts(*buf_ref, rlen);
        let crc = crc32c(raw_slice);
        let mut out_len = 0u64;
        let (mut hm, mut hmr, mut rr) = (false, false, false);
        sift_f2b_hook_write_meta(out, &mut out_len, &mut hm, &mut hmr, &mut rr);
        e.crc = crc;
        e.blob_off = out_len - base_off;
        *crc_out = crc;
        Ok(())
    }
}
pub(crate) unsafe fn sift_rs_f2b_opt_read_old_ents(
    old_ctree: *mut c_void,
    old_blob_off: u64,
    old_blob_len: u64,
    old_cnt_out: &mut u32,
    ents_out: &mut *mut CScopeOptSubEntry,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        *old_cnt_out = 0;
        *ents_out = ptr::null_mut();
        if old_ctree.is_null() || old_blob_len < 8 {
            return Ok(());
        }
        let (mut om, mut oc) = (0u32, 0u32);
        crate::scope::store::pg_leaf::ctree_packed_read(
            old_ctree,
            old_blob_off,
            4,
            (&raw mut om).cast(),
        )?;
        if om != SIFT_SCOPE_OPT_VAR_BIT {
            return Ok(());
        }
        crate::scope::store::pg_leaf::ctree_packed_read(
            old_ctree,
            old_blob_off + old_blob_len - 4,
            4,
            (&raw mut oc).cast(),
        )?;
        let esz = size_of::<CScopeOptSubEntry>() as u64;
        if oc == 0 || u64::from(oc) * esz + 8 > old_blob_len {
            return Ok(());
        }
        let oidx = old_blob_off + old_blob_len - 4 - u64::from(oc) * esz;
        let ents = host_palloc((oc as usize) * size_of::<CScopeOptSubEntry>(), false)?
            .cast::<CScopeOptSubEntry>();
        crate::scope::store::pg_leaf::ctree_packed_read(
            old_ctree,
            oidx,
            u64::from(oc) * esz,
            ents.cast::<c_void>(),
        )?;
        *old_cnt_out = oc;
        *ents_out = ents;
        Ok(())
    }
}
pub(crate) unsafe fn sift_rs_f2b_opt_compress_sub(
    out: *mut crate::cube::abi::SiftScopeWriteC,
    ent: *mut CScopeOptSubEntry,
    raw_buf: *const u8,
    rlen: u32,
    level: i32,
    comp_buf: &mut *mut u8,
    comp_cap: &mut usize,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let rlen_u = rlen as usize;
        let bound = sift_host_colz_bound(SIFT_CC_ALG_ZSTD, rlen_u).max(rlen_u);
        let (e, cap_ref, buf_ref) = (&mut *ent, &mut *comp_cap, &mut *comp_buf);
        let mut eb = SiftErrBuf::default();
        crate::scope::store::host_grow_buf(ptr::null_mut(), buf_ref, cap_ref, bound)?;
        let mut clen = 0usize;
        let zst =
            sift_host_zstd_compress(raw_buf, rlen_u, level, *buf_ref, bound, &mut clen, &mut eb);
        if zst == SiftStatus::Ok && clen > 0 && clen < rlen_u {
            crate::scope::store::write_scope_data(out, (*buf_ref).cast(), clen as u64)?;
            e.comp_len = clen as u32;
        } else {
            crate::scope::store::write_scope_data(out, raw_buf.cast(), u64::from(rlen))?;
            e.comp_len = rlen | SIFT_SCOPE_OPT_RAW_BIT;
        }
        Ok(())
    }
}
pub unsafe fn sift_scope_preserve_stream_direct(
    obj: *const CSiftScopeSection,
    old: *const c_void,
    hot: bool,
    stream_start: u64,
    stream_end: u64,
    segs_ptr: *mut CScopeStreamSeg,
) -> u16 {
    unsafe {
        if stream_end <= stream_start || old.is_null() {
            return 0;
        }
        if !sift_f2b_hook_preserve_check(obj, old, hot) {
            return 0;
        }
        let (mut start_ptr, mut nchunks, mut base, mut chunks_ptr, mut cow_ptr) =
            (ptr::null(), 0u16, 0u64, ptr::null(), ptr::null());
        sift_f2b_hook_ctree_reuse_meta(
            old.cast(),
            hot,
            &mut start_ptr,
            &mut nchunks,
            &mut base,
            &mut chunks_ptr,
            &mut cow_ptr,
        );
        if chunks_ptr.is_null() {
            return 0;
        }
        let (chunks, segs) = (
            slice::from_raw_parts(chunks_ptr, usize::from(nchunks)),
            slice::from_raw_parts_mut(segs_ptr, SIFT_SCOPE_CTREE_MAX_CHUNKS),
        );
        let mut selected = [false; SIFT_SCOPE_CTREE_MAX_CHUNKS];
        let mut cursor = stream_start;
        let (mut reused_bytes, mut n, mut ref_i) = (0u64, 0usize, 0u32);
        let mut chunk_k = u16::MAX;
        let (mut k, mut len, mut dst) = (0u16, 0u64, 0u64);
        let chunk_b = SIFT_SCOPE_CHUNK_BYTES as u64;
        loop {
            let found = sift_scope_chunk_next_reusable_keys(SiftScopeChunkNextReusableKeysArgs {
                obj,
                old,
                hot,
                ref_i: &mut ref_i,
                chunk_k: &mut chunk_k,
                selected: selected.as_ptr(),
                cursor,
                limit: stream_end,
                skip_empty: true,
                k_out: &mut k,
                len_out: &mut len,
                dst_out: &mut dst,
                key_first_out: ptr::null_mut(),
                key_count_out: ptr::null_mut(),
            });
            if !found {
                break;
            }
            let was = &chunks[usize::from(k)];
            let push_raw_gap = |segs: &mut [CScopeStreamSeg],
                                n: &mut usize,
                                cursor: &mut u64,
                                limit: u64|
             -> bool {
                while *cursor < limit {
                    if *n >= SIFT_SCOPE_CTREE_MAX_CHUNKS {
                        return false;
                    }
                    let take = (limit - *cursor).min(chunk_b);
                    segs[*n] = CScopeStreamSeg {
                        off: *cursor,
                        len: take,
                        ..CScopeStreamSeg::default()
                    };
                    *n += 1;
                    *cursor += take;
                }
                true
            };
            if !push_raw_gap(segs, &mut n, &mut cursor, dst) || n >= SIFT_SCOPE_CTREE_MAX_CHUNKS {
                return 0;
            }
            segs[n] = CScopeStreamSeg {
                off: dst,
                len,
                k0: was.key_first,
                k1: was.key_first + was.key_count,
                has_keys: was.key_count > 0,
                pad0: 0,
                reused: k + 1,
                pad1: 0,
            };
            n += 1;
            selected[usize::from(k)] = true;
            reused_bytes += len;
            cursor = dst + len;
        }
        while cursor < stream_end {
            if n >= SIFT_SCOPE_CTREE_MAX_CHUNKS {
                return 0;
            }
            let take = (stream_end - cursor).min(chunk_b);
            segs[n] = CScopeStreamSeg {
                off: cursor,
                len: take,
                ..CScopeStreamSeg::default()
            };
            n += 1;
            cursor += take;
        }
        if reused_bytes == 0 || reused_bytes * 4 < (stream_end - stream_start) * 3 {
            return 0;
        }
        n as u16
    }
}
pub(crate) struct SiftRsF2bFillChunkKeysArgs {
    pub(crate) raw_obj: *const CSiftScopeSection,
    pub(crate) kl_ptr: *const CScopeKeyLayout,
    pub(crate) old_ctree: *const c_void,
    pub(crate) stable_cow: bool,
    pub(crate) direct: bool,
    pub(crate) hot_segs_ptr: *const CScopeStreamSeg,
    pub(crate) nhot_segs: u16,
    pub(crate) cold_segs_ptr: *const CScopeStreamSeg,
    pub(crate) ncold_segs: u16,
    pub(crate) chunks_ptr: *mut CScopeKeyRangeChunk,
    pub(crate) nchunks: u16,
}
pub(crate) unsafe fn sift_rs_f2b_fill_chunk_keys(
    SiftRsF2bFillChunkKeysArgs {
        raw_obj,
        kl_ptr,
        old_ctree,
        stable_cow,
        direct,
        hot_segs_ptr,
        nhot_segs,
        cold_segs_ptr,
        ncold_segs,
        chunks_ptr,
        nchunks,
    }: SiftRsF2bFillChunkKeysArgs,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let kl = *kl_ptr;
        if kl.l2_roots_base == 0 || nchunks == 0 {
            return Ok(());
        }
        let hot_segs = if nhot_segs == 0 || hot_segs_ptr.is_null() {
            &[]
        } else {
            slice::from_raw_parts(hot_segs_ptr, usize::from(nhot_segs))
        };
        let cold_segs = if ncold_segs == 0 || cold_segs_ptr.is_null() {
            &[]
        } else {
            slice::from_raw_parts(cold_segs_ptr, usize::from(ncold_segs))
        };
        let chunks = slice::from_raw_parts_mut(chunks_ptr, usize::from(nchunks));
        let old_chunks: &[CScopeKeyRangeChunk] = if !old_ctree.is_null() {
            let mut sp = ptr::null();
            let mut onc = 0u16;
            let mut base = 0u64;
            let mut ocp = ptr::null();
            let mut cow = ptr::null();
            sift_f2b_hook_ctree_reuse_meta(
                old_ctree.cast(),
                true,
                &mut sp,
                &mut onc,
                &mut base,
                &mut ocp,
                &mut cow,
            );
            if ocp.is_null() {
                &[]
            } else {
                slice::from_raw_parts(ocp, usize::from(onc))
            }
        } else {
            &[]
        };
        let mut min_k = 0u32;
        for c in 0..usize::from(nchunks) {
            let use_hot = c < hot_segs.len() && hot_segs[c].has_keys;
            let arr = if use_hot { hot_segs } else { cold_segs };
            let ks = if use_hot {
                Some(hot_segs[c])
            } else if c < cold_segs.len() && cold_segs[c].has_keys {
                Some(cold_segs[c])
            } else {
                None
            };
            let Some(ks) = ks else {
                continue;
            };
            if ks.reused > 0 && direct && !old_chunks.is_empty() {
                let was = &old_chunks[usize::from(ks.reused - 1)];
                if was.key_count > 0 && was.key_first + was.key_count <= kl.nkeys {
                    chunks[c].key_first = was.key_first;
                    chunks[c].key_count = was.key_count;
                    chunks[c].key_lo = was.key_lo;
                    chunks[c].key_hi = was.key_hi;
                    chunks[c].l1_first = was.l1_first;
                    chunks[c].l1_count = was.l1_count;
                    min_k = min_k.max(was.key_first + was.key_count);
                    continue;
                }
            }
            let mut k0 = ks.k0;
            let mut k1 = ks.k1;
            if ks.reused > 0 && !old_chunks.is_empty() {
                let was = &old_chunks[usize::from(ks.reused - 1)];
                sift_rs_f2b_chunk_key_bound(kl_ptr, was.key_lo, false, &mut k0)?;
                sift_rs_f2b_chunk_key_bound(kl_ptr, was.key_hi, true, &mut k1)?;
            } else if stable_cow && !old_chunks.is_empty() {
                if k0 < min_k {
                    k0 = min_k;
                }
                for seg in &arr[(c + 1)..] {
                    if seg.reused > 0 && seg.has_keys {
                        let nxt = &old_chunks[usize::from(seg.reused - 1)];
                        let mut upper = 0u32;
                        sift_rs_f2b_chunk_key_bound(kl_ptr, nxt.key_lo, false, &mut upper)?;
                        if k1 > upper {
                            k1 = upper;
                        }
                        break;
                    }
                }
            }
            if k0 >= k1 {
                continue;
            }
            min_k = min_k.max(k1);
            chunks[c].key_first = k0;
            chunks[c].key_count = k1 - k0;
            let mut r0 = [0u8; L2_ROOT_SIZE as usize];
            let mut r1 = [0u8; L2_ROOT_SIZE as usize];
            crate::scope::store::read_section_into(
                raw_obj,
                kl.l2_roots_base + u64::from(k0) * L2_ROOT_SIZE as u64,
                L2_ROOT_SIZE as u64,
                r0.as_mut_ptr().cast(),
            )?;
            crate::scope::store::read_section_into(
                raw_obj,
                kl.l2_roots_base + u64::from(k1 - 1) * L2_ROOT_SIZE as u64,
                L2_ROOT_SIZE as u64,
                r1.as_mut_ptr().cast(),
            )?;
            let key_lo = i64::from_le_bytes(r0[0..8].try_into().unwrap_or([0; 8]));
            let key_hi = i64::from_le_bytes(r1[0..8].try_into().unwrap_or([0; 8]));
            let r0_l1_first = le_u32(&r0, 20);
            let r1_l1_first = le_u32(&r1, 20);
            let r1_l1_count = le_u32(&r1, 24);
            chunks[c].key_lo = key_lo;
            chunks[c].key_hi = key_hi;
            chunks[c].l1_first = r0_l1_first;
            chunks[c].l1_count = (r1_l1_first + r1_l1_count).saturating_sub(r0_l1_first);
        }
        Ok(())
    }
}
