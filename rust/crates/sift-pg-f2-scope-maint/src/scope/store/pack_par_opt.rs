use super::pack_par::{
    OptPackBatch, PackQueue, PackWindow, PackedSub, PackedSubs, SIFT_CC_ALG_ZSTD, append_unit, compress_opt_block_zstd,
    pack_slots, reuse_unit, run_pack_window, sift_f2b_hook_pack_threads,
};
use super::{CScopePlaneSpan, SIFT_SCOPE_EXTENT_BIT, host_pfree};
use crate::cube::abi::Section;
use crate::cube::out::ScopeOut;
use crate::f2::consts::{SIFT_OPT_DIR_MAGIC, SIFT_OPT_STREAM_MAGIC_DSET, SIFT_OPT_STREAM_VER, SIFT_OPT_STREAM_VER_V2};
use crate::scope::store::chunk::opt_pack::{try_mark_opt_reused, write_opt_block_payload};
use crate::scope::store::chunk::part_pack::{CScopeOptSubEntry, sift_rs_f2b_opt_read_old_ents};
use crate::scope::store::chunk::planes_io::{le_u16, le_u32, le_u64};
use crate::scope::store::chunk::tree_types::{CScopeChunkReader, CScopePackedRange, CScopeSubChunk, SubIndexPatch};
use core::mem::size_of;
use core::ptr;
use sift_f2_scope_store::chunk_wire::{
    SIFT_SCOPE_CHUNK_BYTES, SIFT_SCOPE_OPT_RAW_BIT, SIFT_SCOPE_OPT_VAR_BIT, SIFT_SCOPE_SUB_PLANES,
};
use sift_f2_wire::page::crc32c;
use sift_host::SiftError;
use sift_pg_base::colz;
fn spans_match_range(
    a: &[CScopePlaneSpan],
    a_base: u64,
    a_len: u64,
    b: &[CScopePlaneSpan],
    b_base: u64,
    b_len: u64,
) -> bool {
    let (mut a_rest, mut b_rest) = (a, b);
    let (a_end, b_end) = (a_base + a_len, b_base + b_len);
    let skip_out = |sl: &[CScopePlaneSpan], base: u64, end: u64| {
        sl.iter()
            .take_while(|sp| {
                u64::from(sp.off) + u64::from(sp.nrec) * u64::from(sp.width) <= base || u64::from(sp.off) >= end
            })
            .count()
    };
    while !a_rest.is_empty() || !b_rest.is_empty() {
        a_rest = &a_rest[skip_out(a_rest, a_base, a_end)..];
        b_rest = &b_rest[skip_out(b_rest, b_base, b_end)..];
        let (Some(sa), Some(sb)) = (a_rest.first(), b_rest.first()) else {
            return a_rest.is_empty() && b_rest.is_empty();
        };
        if (u64::from(sa.off).wrapping_sub(a_base) as i64) != (u64::from(sb.off).wrapping_sub(b_base) as i64)
            || sa.nrec != sb.nrec
            || sa.width != sb.width
        {
            return false;
        }
        a_rest = &a_rest[1..];
        b_rest = &b_rest[1..];
    }
    true
}
/// Packs `raw_len` bytes like [`super::pack_par::pack_subs`], but takes the units that `old_ctree` already has.
pub(crate) unsafe fn pack_or_reuse_subs(
    raw_obj: Section<'_>,
    start: u64,
    raw_len: u64,
    spans: &[CScopePlaneSpan],
    level: i32,
    out: &mut dyn ScopeOut,
    old_ctree: *mut CScopeChunkReader,
    old_blob_off: u64,
    old_blob_len: u64,
    old_raw_off: u64,
    old_raw_len: u64,
) -> Result<PackedSubs, SiftError> {
    unsafe {
        let (base_off, ref_reused) = (out.len(), out.refers_to_reused());
        if raw_len == 0 {
            return Ok(PackedSubs { off: base_off, ..PackedSubs::default() });
        }
        let whole = PackedSubs { off: old_blob_off, len: old_blob_len, patch: None };
        let mut old_nsub = 0u32;
        if !old_ctree.is_null() && old_blob_len >= 4 && old_raw_len > 0 {
            let oct = &*old_ctree;
            let old_spans = &oct.spans[..oct.nspans as usize];
            if spans.is_empty() || spans_match_range(old_spans, old_raw_off, old_raw_len, spans, start, raw_len) {
                if ref_reused && (old_blob_off & SIFT_SCOPE_EXTENT_BIT) != 0 && raw_len == old_raw_len {
                    let same = crate::cube::pool::sift_scpool_find_source(raw_obj, start, raw_len, old_ctree.cast())
                        == Some(old_raw_off);
                    if same {
                        return Ok(whole);
                    }
                }
                let mut nb = [0u8; 4];
                crate::scope::store::pg_leaf::ctree_packed_read(
                    old_ctree.cast(),
                    old_blob_off,
                    4,
                    nb.as_mut_ptr().cast(),
                )?;
                old_nsub = u32::from_le_bytes(nb);
                if old_nsub == 0 || 4 + u64::from(old_nsub) * (size_of::<CScopeSubChunk>() as u64) > old_blob_len {
                    old_nsub = 0;
                }
            }
        }
        let chunk_b = SIFT_SCOPE_CHUNK_BYTES as u64;
        let nsub = super::pack_par::sub_count(raw_len)?;
        let mut old_idx: Vec<CScopeSubChunk> = Vec::new();
        if old_nsub > 0 {
            old_idx.resize(old_nsub as usize, CScopeSubChunk::default());
            let ob = (old_nsub as usize) * size_of::<CScopeSubChunk>();
            crate::scope::store::pg_leaf::ctree_packed_read(
                old_ctree.cast(),
                old_blob_off + 4,
                ob as u64,
                old_idx.as_mut_ptr().cast(),
            )?;
        }
        if !old_idx.is_empty()
            && ref_reused
            && (old_blob_off & SIFT_SCOPE_EXTENT_BIT) != 0
            && raw_len == old_raw_len
            && nsub == old_nsub
        {
            let mut buf = vec![0u8; SIFT_SCOPE_CHUNK_BYTES];
            let mut same = true;
            for i in 0..nsub {
                crate::pg::check_interrupts()?;
                let off = u64::from(i) * chunk_b;
                let len = chunk_b.min(raw_len - off) as usize;
                raw_obj.read_into(start + off, &mut buf[..len])?;
                if crc32c(&buf[..len]) != old_idx[i as usize].crc {
                    same = false;
                    break;
                }
            }
            if same {
                return Ok(whole);
            }
        }
        let mut index = vec![CScopeSubChunk::default(); nsub as usize];
        out.put(&nsub)?;
        let idx_off = out.len();
        out.put_all(&index)?;
        let cap = colz::bound(SIFT_CC_ALG_ZSTD, SIFT_SCOPE_CHUNK_BYTES).max(SIFT_SCOPE_CHUNK_BYTES);
        let wsubs = pack_slots(nsub, cap, false);
        let nthreads = sift_f2b_hook_pack_threads(wsubs);
        let mut raw = vec![0u8; (wsubs as usize) * SIFT_SCOPE_CHUNK_BYTES];
        let mut slots = vec![0u8; (wsubs as usize) * cap];
        let mut planes =
            if !spans.is_empty() { vec![0u8; (nthreads.max(1) as usize) * SIFT_SCOPE_CHUNK_BYTES] } else { Vec::new() };
        let mut subs = vec![PackedSub::default(); wsubs as usize];
        for first in (0..nsub).step_by(wsubs as usize) {
            crate::pg::check_interrupts()?;
            let off = u64::from(first) * chunk_b;
            let len = (u64::from(wsubs) * chunk_b).min(raw_len - off) as u32;
            raw_obj.read_into(start + off, &mut raw[..len as usize])?;
            let wnsub = wsubs.min(nsub - first);
            let planes_ptr = crate::nullable_mut(&mut planes);
            let w = PackWindow {
                raw: raw.as_ptr(),
                start: start + off,
                len,
                nsub: wnsub,
                spans: spans.as_ptr(),
                nspans: spans.len() as u32,
                old_idx: if old_idx.is_empty() { ptr::null() } else { old_idx.as_ptr() },
                old_nsub,
                base_sub: first,
                old_raw_len,
                old_blob_len,
                slots: slots.as_mut_ptr(),
                cap,
                planes: planes_ptr,
                level,
                subs: subs.as_mut_ptr(),
                queue: PackQueue::new(),
            };
            run_pack_window(&w, nthreads.min(wnsub as i32))?;
            for (i, sub) in subs.iter().enumerate().take(wnsub as usize) {
                let gi = (first as usize) + i;
                let off = out.len() - base_off;
                let len = if sub.reused {
                    let copy = &mut slots[i * cap..][..sub.clen as usize];
                    reuse_unit(out, old_ctree, old_blob_off + old_idx[gi].off, copy)?;
                    sub.clen | old_idx[gi].len & SIFT_SCOPE_SUB_PLANES
                } else {
                    let payload = sub.payload(i, &slots, cap, &raw);
                    append_unit(out, payload)?;
                    payload.len() as u32 | sub.planes_flag()
                };
                index[gi] = CScopeSubChunk { off, len, crc: sub.crc };
            }
        }
        Ok(PackedSubs { off: base_off, len: out.len() - base_off, patch: Some(SubIndexPatch { idx_off, index }) })
    }
}
/// Appends the stored bytes of `old_ent` again, read through `copy`, and says whether they are usable.
pub(crate) unsafe fn copy_old_sub(
    old_ctree: *mut CScopeChunkReader,
    out: &mut dyn ScopeOut,
    ent: &mut CScopeOptSubEntry,
    old_ent: &CScopeOptSubEntry,
    old_blob_off: u64,
    old_blob_len: u64,
    copy: &mut Vec<u8>,
) -> Result<bool, SiftError> {
    let clen = old_ent.comp_len & !SIFT_SCOPE_OPT_RAW_BIT;
    if clen == 0 || old_ent.blob_off + u64::from(clen) > old_blob_len {
        return Ok(false);
    }
    copy.resize(copy.len().max(clen as usize), 0);
    let copy = &mut copy[..clen as usize];
    let off = old_blob_off + old_ent.blob_off;
    unsafe { super::pg_leaf::ctree_packed_read(old_ctree.cast(), off, u64::from(clen), copy.as_mut_ptr().cast()) }?;
    out.append(copy)?;
    ent.comp_len = old_ent.comp_len;
    Ok(true)
}
pub(crate) unsafe fn pack_opt_subs(
    raw_obj: Section<'_>,
    start: u64,
    raw_len: u64,
    opt_dir: &CScopePackedRange,
    expect_magic: u32,
    level: i32,
    out: &mut dyn ScopeOut,
    old_ctree: *mut CScopeChunkReader,
    old_blob_off: u64,
    old_blob_len: u64,
    old_raw_off: u64,
    old_raw_len: u64,
) -> Result<PackedSubs, SiftError> {
    unsafe {
        let (base_off, has_mark_reused) = (out.len(), out.takes_reused_marks());
        if raw_len == 0 {
            return Ok(PackedSubs { off: base_off, ..PackedSubs::default() });
        }
        let mut fallback = || {
            pack_or_reuse_subs(
                raw_obj,
                start,
                raw_len,
                &[],
                level,
                out,
                old_ctree,
                old_blob_off,
                old_blob_len,
                old_raw_off,
                old_raw_len,
            )
        };
        let is_v2 = opt_dir.raw_len >= 72;
        let max_sub = if is_v2 { SIFT_SCOPE_CHUNK_BYTES as u64 } else { (SIFT_SCOPE_CHUNK_BYTES * 16) as u64 };
        let (ft_nrestarts, ft_restarts_off, pay_end, restarts_abs) = if is_v2 {
            let od = *opt_dir;
            let mut dh = [0u8; 72];
            raw_obj.read_into(od.raw_off, &mut dh)?;
            let magic = le_u32(&dh, 0);
            let ver = le_u16(&dh, 4);
            let flags = le_u16(&dh, 6);
            if magic != SIFT_OPT_DIR_MAGIC || ver != SIFT_OPT_STREAM_VER_V2 || flags != 0 {
                return fallback();
            }
            let foff = if expect_magic == SIFT_OPT_STREAM_MAGIC_DSET { 8 } else { 40 };
            let fm = le_u32(&dh, foff);
            let fv = le_u16(&dh, foff + 4);
            let nr = le_u32(&dh, foff + 12);
            let ro = le_u64(&dh, foff + 16);
            if fm != expect_magic
                || fv != SIFT_OPT_STREAM_VER_V2
                || nr == 0
                || ro > od.raw_len
                || u64::from(nr) * 8 > od.raw_len - ro
            {
                return fallback();
            }
            (nr, ro, raw_len, od.raw_off + ro)
        } else {
            if raw_len < 32 {
                return fallback();
            }
            let mut ft = [0u8; 32];
            raw_obj.read_into(start + raw_len - 32, &mut ft)?;
            let fm = le_u32(&ft, 0);
            let fv = le_u16(&ft, 4);
            let nr = le_u32(&ft, 12);
            let ro = le_u64(&ft, 16);
            if fm != expect_magic
                || fv != SIFT_OPT_STREAM_VER
                || nr == 0
                || ro > raw_len - 32
                || u64::from(nr) * 8 > raw_len - 32 - ro
            {
                return fallback();
            }
            (nr, ro, ro, start + ro)
        };
        let mut rbytes = vec![0u8; (ft_nrestarts as usize) * 8];
        raw_obj.read_into(restarts_abs, &mut rbytes)?;
        let mut restarts = Vec::with_capacity(ft_nrestarts as usize);
        for b in 0..(ft_nrestarts as usize) {
            restarts.push(le_u64(&rbytes, b * 8));
        }
        let mut ents: Vec<CScopeOptSubEntry> = Vec::new();
        for b in 0..restarts.len() {
            let lo = restarts[b];
            let hi = if b + 1 < restarts.len() { restarts[b + 1] } else { pay_end };
            if lo > hi || hi > pay_end || (b == 0 && lo != 0) {
                return fallback();
            }
            crate::scope::store::chunk::opt_pack::push_opt_blocks(&mut ents, lo, hi, max_sub);
        }
        if !is_v2 {
            crate::scope::store::chunk::opt_pack::push_opt_blocks(&mut ents, ft_restarts_off, raw_len, max_sub);
        }
        let mut old_cnt = 0u32;
        let old_ptr = sift_rs_f2b_opt_read_old_ents(old_ctree.cast(), old_blob_off, old_blob_len, &mut old_cnt)?;
        let mut old_ents: Vec<CScopeOptSubEntry> = Vec::new();
        if !old_ptr.is_null() && old_cnt > 0 {
            old_ents.extend_from_slice(sift_pg_base::guard::opt_slice(old_ptr, old_cnt as usize));
            host_pfree(old_ptr);
        }
        out.put(&SIFT_SCOPE_OPT_VAR_BIT)?;
        let mut copy: Vec<u8> = Vec::new();
        let mut fallback_comp: Vec<u8> = Vec::new();
        let mut batch = OptPackBatch::new(ents.len() as u32, max_sub as usize);
        let mut flush_batch = |out: &mut dyn ScopeOut,
                               batch: &mut OptPackBatch,
                               ents: &mut [CScopeOptSubEntry]|
         -> Result<(), SiftError> {
            batch.flush(
                level,
                |idx, rlen, crc| old_ents.get(idx).is_some_and(|oe| oe.raw_len == rlen && oe.crc == crc),
                |idx, raw_sl, comp_sl, sub| {
                    let ent = &mut ents[idx];
                    ent.crc = sub.crc;
                    ent.blob_off = out.len() - base_off;
                    let mut reused = false;
                    if let Some(&oe) = old_ents.get(idx)
                        && oe.raw_len == ent.raw_len
                        && oe.crc == sub.crc
                    {
                        if try_mark_opt_reused(out, old_blob_off, old_blob_len, &oe, ent)? {
                            return Ok(());
                        }
                        reused = copy_old_sub(old_ctree, out, ent, &oe, old_blob_off, old_blob_len, &mut copy)?;
                    }
                    if !reused {
                        let comp = if sub.compressed {
                            comp_sl
                        } else {
                            compress_opt_block_zstd(raw_sl, level, &mut fallback_comp)
                        };
                        write_opt_block_payload(out, raw_sl, comp, ent)?;
                    }
                    crate::scope::store::chunk::opt_pack::mark_opt_sub_range(out, base_off, ent.blob_off)
                },
            )
        };
        for i in 0..ents.len() {
            crate::pg::check_interrupts()?;
            let rlen = ents[i].raw_len;
            let raw_off = ents[i].raw_off;
            if has_mark_reused
                && let Some(&oe) = old_ents.get(i)
                && oe.raw_len == rlen
            {
                let same = crate::cube::pool::sift_scpool_find_source(
                    raw_obj,
                    start + raw_off,
                    u64::from(rlen),
                    old_ctree.cast(),
                ) == Some(old_raw_off + oe.raw_off);
                if same {
                    if !batch.is_empty() {
                        flush_batch(out, &mut batch, &mut ents)?;
                    }
                    let blob_off = out.len() - base_off;
                    if try_mark_opt_reused(out, old_blob_off, old_blob_len, &oe, &mut ents[i])? {
                        (ents[i].crc, ents[i].blob_off) = (oe.crc, blob_off);
                        continue;
                    }
                }
            }
            batch.push_read(raw_obj, start + raw_off, i, rlen)?;
            if batch.is_full() {
                flush_batch(out, &mut batch, &mut ents)?;
            }
        }
        if !batch.is_empty() {
            flush_batch(out, &mut batch, &mut ents)?;
        }
        crate::scope::store::chunk::opt_pack::finish_opt_entries(out, &ents)?;
        Ok(PackedSubs { off: base_off, len: out.len() - base_off, patch: None })
    }
}
