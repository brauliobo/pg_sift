use super::pack_par::{
    OptPackBatch, PackQueue, PackWindow, PackedSub, SIFT_CC_ALG_ZSTD, compress_opt_block_zstd,
    emit_sub, pack_slots, par_raw_read, run_pack_window, sift_f2b_hook_pack_threads,
};
use super::{
    CScopePlaneSpan, CSiftScopeSection, MAX_ALLOC_SIZE, SEC_SCOPE_COW_CHUNK, SIFT_SCOPE_EXTENT_BIT,
    host_palloc, host_pfree, status_to_err,
};
use crate::c::{sift_host_alloc, sift_host_colz_bound, sift_host_realloc};
use crate::f2::consts::{
    SIFT_OPT_DIR_MAGIC, SIFT_OPT_STREAM_MAGIC_DSET, SIFT_OPT_STREAM_VER, SIFT_OPT_STREAM_VER_V2,
};
use crate::scope::store::chunk::part_pack::{CScopeOptSubEntry, sift_rs_f2b_opt_read_old_ents};
use crate::scope::store::chunk::planes_io::{
    le_u16, le_u32, le_u64, sift_f2b_hook_write_add_len, sift_f2b_hook_write_mark_reused,
    sift_f2b_hook_write_meta,
};
use crate::scope::store::chunk::tree_types::{
    CScopeChunkReader, CScopePackedRange, CScopeSubChunk, CScopeSubIndexPatch,
};
use core::mem::size_of;
use core::{ptr, slice};
use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_f2_scope_store::chunk_wire::{
    SIFT_SCOPE_CHUNK_BYTES, SIFT_SCOPE_OPT_RAW_BIT, SIFT_SCOPE_OPT_VAR_BIT, SIFT_SCOPE_SUB_PLANES,
};
use sift_f2_wire::page::crc32c;
use sift_host::SiftError;
fn spans_match_range(
    a: &[CScopePlaneSpan],
    a_base: u64,
    a_len: u64,
    b: &[CScopePlaneSpan],
    b_base: u64,
    b_len: u64,
) -> bool {
    let (mut ia, mut ib) = (0usize, 0usize);
    let (a_end, b_end) = (a_base + a_len, b_base + b_len);
    while ia < a.len() || ib < b.len() {
        while ia < a.len()
            && (u64::from(a[ia].off) + u64::from(a[ia].nrec) * u64::from(a[ia].width) <= a_base
                || u64::from(a[ia].off) >= a_end)
        {
            ia += 1;
        }
        while ib < b.len()
            && (u64::from(b[ib].off) + u64::from(b[ib].nrec) * u64::from(b[ib].width) <= b_base
                || u64::from(b[ib].off) >= b_end)
        {
            ib += 1;
        }
        if ia == a.len() || ib == b.len() {
            return ia == a.len() && ib == b.len();
        }
        if (u64::from(a[ia].off).wrapping_sub(a_base) as i64)
            != (u64::from(b[ib].off).wrapping_sub(b_base) as i64)
            || a[ia].nrec != b[ib].nrec
            || a[ia].width != b[ib].width
        {
            return false;
        }
        ia += 1;
        ib += 1;
    }
    true
}
pub(crate) unsafe fn sift_rs_f2b_pack_or_reuse_subs(
    raw_obj: *const CSiftScopeSection,
    start: u64,
    raw_len: u64,
    spans_ptr: *const CScopePlaneSpan,
    nspans: u32,
    level: i32,
    out: *mut crate::cube::abi::SiftScopeWriteC,
    old_ctree: *mut CScopeChunkReader,
    old_blob_off: u64,
    old_blob_len: u64,
    old_raw_off: u64,
    old_raw_len: u64,
    new_blob_off: *mut u64,
    patch: *mut CScopeSubIndexPatch,
    bytes_out: *mut u64,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let (base_off, _, _, ref_reused) = super::scope_write_meta(out);
        *patch = CScopeSubIndexPatch::default();
        *new_blob_off = base_off;
        *bytes_out = 0;
        if raw_len == 0 {
            return Ok(());
        }
        let spans = super::c_slice(spans_ptr, nspans);
        let mut old_nsub = 0u32;
        if !old_ctree.is_null() && old_blob_len >= 4 && old_raw_len > 0 {
            let oct = &*old_ctree;
            let spans_ok = nspans == 0
                || spans_match_range(
                    &oct.spans[..oct.nspans as usize],
                    old_raw_off,
                    old_raw_len,
                    spans,
                    start,
                    raw_len,
                );
            if spans_ok {
                if ref_reused
                    && (old_blob_off & SIFT_SCOPE_EXTENT_BIT) != 0
                    && raw_len == old_raw_len
                {
                    let same = crate::cube::pool::sift_scpool_find_source(
                        raw_obj.cast(),
                        start,
                        raw_len,
                        old_ctree.cast(),
                    ) == Some(old_raw_off);
                    if same {
                        *new_blob_off = old_blob_off;
                        *bytes_out = old_blob_len;
                        return Ok(());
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
                if old_nsub == 0
                    || 4 + u64::from(old_nsub) * (size_of::<CScopeSubChunk>() as u64) > old_blob_len
                {
                    old_nsub = 0;
                }
            }
        }
        let chunk_b = SIFT_SCOPE_CHUNK_BYTES as u64;
        let nsub64 = raw_len.div_ceil(chunk_b);
        if nsub64 > (MAX_ALLOC_SIZE / size_of::<CScopeSubChunk>()) as u64 {
            return Err(SiftError::limit(
                "scope summary packed section exceeds sub-chunk limit",
                "Use fewer keys per member or cluster the scope.",
            ));
        }
        let nsub = nsub64 as u32;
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
                par_raw_read(raw_obj, start + off, &mut buf[..len])?;
                if crc32c(&buf[..len]) != old_idx[i as usize].crc {
                    same = false;
                    break;
                }
            }
            if same {
                *new_blob_off = old_blob_off;
                *bytes_out = old_blob_len;
                return Ok(());
            }
        }
        let idx_bytes = (nsub as usize) * size_of::<CScopeSubChunk>();
        let new_idx_ptr = host_palloc(idx_bytes, true)?.cast::<CScopeSubChunk>();
        let new_idx = sift_pg_base::guard::opt_slice_mut(new_idx_ptr, nsub as usize);
        let (base_off, _, _, _) = super::scope_write_meta(out);
        super::write_scope_data(out, (&raw const nsub).cast(), 4)?;
        let idx_off = base_off + 4;
        super::write_scope_data(out, new_idx_ptr.cast(), idx_bytes as u64)?;
        let cap = sift_host_colz_bound(SIFT_CC_ALG_ZSTD, SIFT_SCOPE_CHUNK_BYTES)
            .max(SIFT_SCOPE_CHUNK_BYTES);
        let wsubs = pack_slots(nsub, cap, false);
        let nthreads = sift_f2b_hook_pack_threads(wsubs);
        let mut raw = vec![0u8; (wsubs as usize) * SIFT_SCOPE_CHUNK_BYTES];
        let mut slots = vec![0u8; (wsubs as usize) * cap];
        let mut planes = if nspans > 0 {
            vec![0u8; (nthreads.max(1) as usize) * SIFT_SCOPE_CHUNK_BYTES]
        } else {
            Vec::new()
        };
        let mut subs = vec![PackedSub::default(); wsubs as usize];
        let mut first = 0u32;
        while first < nsub {
            crate::pg::check_interrupts()?;
            let off = u64::from(first) * chunk_b;
            let len = (u64::from(wsubs) * chunk_b).min(raw_len - off) as u32;
            par_raw_read(raw_obj, start + off, &mut raw[..len as usize])?;
            let wnsub = wsubs.min(nsub - first);
            let planes_ptr = crate::nullable_mut(&mut planes);
            let w = PackWindow {
                raw: raw.as_ptr(),
                start: start + off,
                len,
                nsub: wnsub,
                spans: spans_ptr,
                nspans,
                old_idx: if old_idx.is_empty() {
                    ptr::null()
                } else {
                    old_idx.as_ptr()
                },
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
                if sub.reused {
                    let old_flags = old_idx[gi].len & SIFT_SCOPE_SUB_PLANES;
                    new_idx[gi] = emit_sub(
                        out,
                        base_off,
                        old_ctree,
                        old_blob_off + old_idx[gi].off,
                        ptr::null(),
                        slots[i * cap..].as_mut_ptr(),
                        sub.clen,
                        old_flags,
                        sub.crc,
                    )?;
                } else {
                    let payload = sub.payload(i, &slots, cap, &raw);
                    new_idx[gi] = emit_sub(
                        out,
                        base_off,
                        ptr::null_mut(),
                        0,
                        payload.as_ptr(),
                        ptr::null_mut(),
                        payload.len() as u32,
                        if sub.clen != 0 && sub.planes {
                            SIFT_SCOPE_SUB_PLANES
                        } else {
                            0
                        },
                        sub.crc,
                    )?;
                }
            }
            first += wsubs;
        }
        let end_len = super::scope_write_meta(out).0;
        *patch = CScopeSubIndexPatch {
            idx_off,
            nsub,
            pad: 0,
            index: new_idx_ptr,
        };
        *bytes_out = end_len - base_off;
        Ok(())
    }
}
pub(crate) unsafe fn sift_rs_f2b_opt_copy_old_sub(
    old_ctree: *mut CScopeChunkReader,
    out: *mut crate::cube::abi::SiftScopeWriteC,
    ent: *mut CScopeOptSubEntry,
    old_ent: *const CScopeOptSubEntry,
    old_blob_off: u64,
    old_blob_len: u64,
    comp_buf: &mut *mut u8,
    comp_cap: &mut usize,
    ok_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let oe = *old_ent;
        let clen = oe.comp_len & !SIFT_SCOPE_OPT_RAW_BIT;
        if clen == 0 || oe.blob_off + u64::from(clen) > old_blob_len {
            *ok_out = false;
            return Ok(());
        }
        let mut eb = SiftErrBuf::default();
        let (buf_ref, cap_ref) = (&mut *comp_buf, &mut *comp_cap);
        if (clen as usize) > *cap_ref {
            let new_p = if (*buf_ref).is_null() {
                sift_host_alloc(
                    ptr::null_mut::<HostMemCtx>(),
                    ptr::null_mut(),
                    clen as usize,
                    8,
                    false,
                    &mut eb,
                )
            } else {
                sift_host_realloc((*buf_ref).cast(), ptr::null_mut(), clen as usize, &mut eb)
            };
            if new_p.is_null() {
                return Err(SiftError::from_err_buf(SiftStatus::ErrOom, &eb));
            }
            *buf_ref = new_p.cast::<u8>();
            *cap_ref = clen as usize;
        }
        crate::scope::store::pg_leaf::ctree_packed_read(
            old_ctree.cast(),
            old_blob_off + oe.blob_off,
            u64::from(clen),
            (*buf_ref).cast(),
        )?;
        super::write_scope_data(out, (*buf_ref).cast(), u64::from(clen))?;
        (*ent).comp_len = oe.comp_len;
        *ok_out = true;
        Ok(())
    }
}
fn opt_try_cow_reuse(
    out: *mut crate::cube::abi::SiftScopeWriteC,
    base_off: u64,
    ent: &mut CScopeOptSubEntry,
    old_ent: CScopeOptSubEntry,
    old_blob_off: u64,
    old_blob_len: u64,
) -> Result<bool, SiftError> {
    unsafe {
        let clen = old_ent.comp_len & !SIFT_SCOPE_OPT_RAW_BIT;
        let (cur_len, _, has_mark_reused, _) = super::scope_write_meta(out);
        if !has_mark_reused || clen == 0 || old_ent.blob_off + u64::from(clen) > old_blob_len {
            return Ok(false);
        }
        let ok = sift_pg_base::guard::host_out(false, |output, eb| {
            crate::status_of(
                eb,
                sift_f2b_hook_write_mark_reused(
                    &*out,
                    old_blob_off + old_ent.blob_off,
                    u64::from(clen),
                    SEC_SCOPE_COW_CHUNK,
                    output,
                ),
            )
        })?;
        if !ok {
            return Ok(false);
        }
        ent.crc = old_ent.crc;
        ent.blob_off = cur_len - base_off;
        ent.comp_len = old_ent.comp_len;
        sift_f2b_hook_write_add_len(out, u64::from(clen));
        Ok(true)
    }
}
pub(crate) unsafe fn sift_rs_f2b_pack_opt_subs(
    raw_obj: *const CSiftScopeSection,
    start: u64,
    raw_len: u64,
    opt_dir_ptr: *const CScopePackedRange,
    expect_magic: u32,
    level: i32,
    out: *mut crate::cube::abi::SiftScopeWriteC,
    old_ctree: *mut CScopeChunkReader,
    old_blob_off: u64,
    old_blob_len: u64,
    old_raw_off: u64,
    old_raw_len: u64,
    new_blob_off: *mut u64,
    patch: *mut CScopeSubIndexPatch,
    bytes_out: *mut u64,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let (mut base_off, mut has_mark, mut has_mark_reused, mut _rr) =
            (0u64, false, false, false);
        sift_f2b_hook_write_meta(
            out,
            &mut base_off,
            &mut has_mark,
            &mut has_mark_reused,
            &mut _rr,
        );
        *patch = CScopeSubIndexPatch::default();
        *new_blob_off = base_off;
        *bytes_out = 0;
        if raw_len == 0 {
            return Ok(());
        }
        let mut eb = SiftErrBuf::default();
        let fallback = |eb: &mut SiftErrBuf| -> Result<(), SiftError> {
            let st = crate::guard::run_ffi(eb, || {
                sift_rs_f2b_pack_or_reuse_subs(
                    raw_obj,
                    start,
                    raw_len,
                    ptr::null(),
                    0,
                    level,
                    out,
                    old_ctree,
                    old_blob_off,
                    old_blob_len,
                    old_raw_off,
                    old_raw_len,
                    new_blob_off,
                    patch,
                    bytes_out,
                )
            });
            status_to_err(st, eb)
        };
        let is_v2 = !opt_dir_ptr.is_null() && { (*opt_dir_ptr).raw_len >= 72 };
        let max_sub = if is_v2 {
            SIFT_SCOPE_CHUNK_BYTES as u64
        } else {
            (SIFT_SCOPE_CHUNK_BYTES * 16) as u64
        };
        let (ft_nrestarts, ft_restarts_off, pay_end, restarts_abs) = if is_v2 {
            let od = *opt_dir_ptr;
            let mut dh = [0u8; 72];
            par_raw_read(raw_obj, od.raw_off, &mut dh)?;
            let magic = le_u32(&dh, 0);
            let ver = le_u16(&dh, 4);
            let flags = le_u16(&dh, 6);
            if magic != SIFT_OPT_DIR_MAGIC || ver != SIFT_OPT_STREAM_VER_V2 || flags != 0 {
                return fallback(&mut eb);
            }
            let foff = if expect_magic == SIFT_OPT_STREAM_MAGIC_DSET {
                8
            } else {
                40
            };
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
                return fallback(&mut eb);
            }
            (nr, ro, raw_len, od.raw_off + ro)
        } else {
            if raw_len < 32 {
                return fallback(&mut eb);
            }
            let mut ft = [0u8; 32];
            par_raw_read(raw_obj, start + raw_len - 32, &mut ft)?;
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
                return fallback(&mut eb);
            }
            (nr, ro, ro, start + ro)
        };
        let mut rbytes = vec![0u8; (ft_nrestarts as usize) * 8];
        par_raw_read(raw_obj, restarts_abs, &mut rbytes)?;
        let mut restarts = Vec::with_capacity(ft_nrestarts as usize);
        for b in 0..(ft_nrestarts as usize) {
            restarts.push(le_u64(&rbytes, b * 8));
        }
        let mut ents: Vec<CScopeOptSubEntry> = Vec::new();
        for b in 0..restarts.len() {
            let lo = restarts[b];
            let hi = if b + 1 < restarts.len() {
                restarts[b + 1]
            } else {
                pay_end
            };
            if lo > hi || hi > pay_end || (b == 0 && lo != 0) {
                return fallback(&mut eb);
            }
            crate::scope::store::chunk::opt_pack::push_opt_blocks(&mut ents, lo, hi, max_sub);
        }
        if !is_v2 {
            crate::scope::store::chunk::opt_pack::push_opt_blocks(
                &mut ents,
                ft_restarts_off,
                raw_len,
                max_sub,
            );
        }
        let mut old_cnt = 0u32;
        let mut old_ptr = ptr::null_mut();
        sift_rs_f2b_opt_read_old_ents(
            old_ctree.cast(),
            old_blob_off,
            old_blob_len,
            &mut old_cnt,
            &mut old_ptr,
        )?;
        let mut old_ents: Vec<CScopeOptSubEntry> = Vec::new();
        if !old_ptr.is_null() && old_cnt > 0 {
            old_ents.extend_from_slice(slice::from_raw_parts(old_ptr, old_cnt as usize));
            host_pfree(old_ptr);
        }
        sift_f2b_hook_write_meta(
            out,
            &mut base_off,
            &mut has_mark,
            &mut has_mark_reused,
            &mut _rr,
        );
        let marker = SIFT_SCOPE_OPT_VAR_BIT;
        super::write_scope_data(out, (&raw const marker).cast(), 4)?;
        let mut comp_buf: *mut u8 = ptr::null_mut();
        let mut comp_cap = 0usize;
        let mut fallback_comp: Vec<u8> = Vec::new();
        let mut batch = OptPackBatch::new(ents.len() as u32, max_sub as usize);
        let flush_batch = |batch: &mut OptPackBatch,
                           ents: &mut [CScopeOptSubEntry],
                           comp_buf: &mut *mut u8,
                           comp_cap: &mut usize,
                           fallback_comp: &mut Vec<u8>|
         -> Result<(), SiftError> {
            batch.flush(
                level,
                |idx, rlen, crc| {
                    old_ents
                        .get(idx)
                        .is_some_and(|oe| oe.raw_len == rlen && oe.crc == crc)
                },
                |idx, raw_sl, comp_sl, sub| {
                    let ent = &mut ents[idx];
                    ent.crc = sub.crc;
                    ent.blob_off = super::scope_write_meta(out).0 - base_off;
                    let mut reused = false;
                    if let Some(&oe) = old_ents.get(idx)
                        && oe.raw_len == ent.raw_len
                        && oe.crc == sub.crc
                    {
                        if opt_try_cow_reuse(out, base_off, ent, oe, old_blob_off, old_blob_len)? {
                            return Ok(());
                        }
                        sift_rs_f2b_opt_copy_old_sub(
                            old_ctree,
                            out,
                            ent,
                            &raw const oe,
                            old_blob_off,
                            old_blob_len,
                            comp_buf,
                            comp_cap,
                            &mut reused,
                        )?;
                    }
                    if !reused {
                        let comp = if sub.compressed {
                            comp_sl
                        } else {
                            compress_opt_block_zstd(raw_sl, level, fallback_comp)
                        };
                        if let Some(c) = comp
                            && !c.is_empty()
                            && c.len() < raw_sl.len()
                        {
                            super::scope_write_bytes(out, c)?;
                            ent.comp_len = c.len() as u32;
                        } else {
                            super::scope_write_bytes(out, raw_sl)?;
                            ent.comp_len = (raw_sl.len() as u32) | SIFT_SCOPE_OPT_RAW_BIT;
                        }
                    }
                    crate::scope::store::chunk::opt_pack::mark_opt_sub_range(
                        out,
                        base_off,
                        ent.blob_off,
                    )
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
                    raw_obj.cast(),
                    start + raw_off,
                    u64::from(rlen),
                    old_ctree.cast(),
                ) == Some(old_raw_off + oe.raw_off);
                if same {
                    if !batch.is_empty() {
                        flush_batch(
                            &mut batch,
                            &mut ents,
                            &mut comp_buf,
                            &mut comp_cap,
                            &mut fallback_comp,
                        )?;
                    }
                    if opt_try_cow_reuse(
                        out,
                        base_off,
                        &mut ents[i],
                        oe,
                        old_blob_off,
                        old_blob_len,
                    )? {
                        continue;
                    }
                }
            }
            batch.push_read(raw_obj, start + raw_off, i, rlen)?;
            if batch.is_full() {
                flush_batch(
                    &mut batch,
                    &mut ents,
                    &mut comp_buf,
                    &mut comp_cap,
                    &mut fallback_comp,
                )?;
            }
        }
        if !batch.is_empty() {
            flush_batch(
                &mut batch,
                &mut ents,
                &mut comp_buf,
                &mut comp_cap,
                &mut fallback_comp,
            )?;
        }
        let cnt = ents.len() as u32;
        crate::scope::store::chunk::opt_pack::finish_opt_entries(out, &ents, cnt)?;
        host_pfree(comp_buf);
        let mut final_len = 0u64;
        sift_f2b_hook_write_meta(
            out,
            &mut final_len,
            &mut has_mark,
            &mut has_mark_reused,
            &mut _rr,
        );
        *bytes_out = final_len - base_off;
        Ok(())
    }
}
