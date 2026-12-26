//! Reusable sub-chunk & optional-stream packers replacing the second half of
//! `src/col/f2/scope/pack_par.c`.

use core::ffi::c_void;
use core::mem::size_of;
use core::ptr;
use core::slice;
use core::sync::atomic::{AtomicBool, AtomicU32};

use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_f2_scope_store::chunk_wire::{
    SIFT_SCOPE_CHUNK_BYTES, SIFT_SCOPE_OPT_RAW_BIT, SIFT_SCOPE_OPT_VAR_BIT, SIFT_SCOPE_SUB_PLANES,
};
use sift_f2_wire::page::crc32c;
use sift_host::SiftError;

use super::chunk_part_pack::{
    CScopeOptSubEntry, sift_rs_f2b_opt_compress_sub, sift_rs_f2b_opt_prepare_sub,
    sift_rs_f2b_opt_read_old_ents,
};
use super::chunk_planes_io::{
    le_u16, le_u32, le_u64, sift_f2b_hook_scope_write, sift_f2b_hook_scpool_same_source,
    sift_f2b_hook_write_add_len, sift_f2b_hook_write_mark_reused, sift_f2b_hook_write_meta,
};
use super::chunk_tree_types::{
    CScopeChunkReader, CScopePackedRange, CScopeSubChunk, CScopeSubIndexPatch,
};
use super::pack_par::{
    PackWindow, PackedSub, SIFT_CC_ALG_ZSTD, emit_sub, pack_slots, par_raw_read, run_pack_window,
    sift_f2b_hook_ctree_packed_read, sift_f2b_hook_pack_threads,
};
use super::{
    CScopePlaneSpan, CSiftScopeSection, MAX_ALLOC_SIZE, SEC_SCOPE_COW_CHUNK, SIFT_SCOPE_EXTENT_BIT,
    host_palloc, host_pfree, status_to_err,
};
use crate::c_host::{
    sift_host_alloc, sift_host_check_interrupts, sift_host_colz_bound, sift_host_realloc,
};
use crate::ffi_guard;

#[allow(unused_imports)]
use crate::f2::consts::SIFT_OPT_DIR_MAGIC;
#[allow(unused_imports)]
use crate::f2::consts::SIFT_OPT_STREAM_MAGIC_DSET;
#[allow(unused_imports)]
use crate::f2::consts::SIFT_OPT_STREAM_VER;
#[allow(unused_imports)]
use crate::f2::consts::SIFT_OPT_STREAM_VER_V2;

fn spans_match_range(
    a: &[CScopePlaneSpan],
    a_base: u64,
    a_len: u64,
    b: &[CScopePlaneSpan],
    b_base: u64,
    b_len: u64,
) -> bool {
    let mut ia = 0usize;
    let mut ib = 0usize;
    let a_end = a_base + a_len;
    let b_end = b_base + b_len;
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

/// Replaces `sift_scope_pack_or_reuse_subs` (`src/col/f2/scope/pack_par.c`).
///
/// # Safety
/// All non-optional pointers must satisfy the C signature contract.
pub(crate) unsafe fn sift_rs_f2b_pack_or_reuse_subs(
    raw_obj: *const CSiftScopeSection,
    start: u64,
    raw_len: u64,
    spans_ptr: *const CScopePlaneSpan,
    nspans: u32,
    level: i32,
    out: *mut c_void,
    old_ctree: *mut CScopeChunkReader,
    old_blob_off: u64,
    old_blob_len: u64,
    old_raw_off: u64,
    old_raw_len: u64,
    new_blob_off: *mut u64,
    patch: *mut CScopeSubIndexPatch,
    bytes_out: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let (base_off, _, _, ref_reused) = super::scope_write_meta(out);
        // SAFETY: clears output pointers.
        unsafe {
            *patch = CScopeSubIndexPatch::default();
            *new_blob_off = base_off;
            *bytes_out = 0;
        }
        if raw_len == 0 {
            return Ok(());
        }
        // SAFETY: `spans_ptr` holds `nspans` entries when non-null.
        let spans = unsafe { super::c_slice(spans_ptr, nspans) };
        let mut old_nsub = 0u32;
        if !old_ctree.is_null() && old_blob_len >= 4 && old_raw_len > 0 {
            // SAFETY: `old_ctree` is valid.
            let oct = unsafe { &*old_ctree };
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
                    let mut same = false;
                    crate::guard::host_try(|eb| {
                        // SAFETY: guarded `sift_scpool_same_source`.
                        unsafe {
                            sift_f2b_hook_scpool_same_source(
                                raw_obj,
                                start,
                                raw_len,
                                old_ctree.cast(),
                                old_raw_off,
                                &mut same,
                                eb,
                            )
                        }
                    })?;
                    if same {
                        // SAFETY: outputs are writable.
                        unsafe {
                            *new_blob_off = old_blob_off;
                            *bytes_out = old_blob_len;
                        }
                        return Ok(());
                    }
                }
                let mut nb = [0u8; 4];
                crate::guard::host_try(|eb| {
                    // SAFETY: guarded packed read.
                    unsafe {
                        sift_f2b_hook_ctree_packed_read(
                            old_ctree.cast(),
                            old_blob_off,
                            4,
                            nb.as_mut_ptr().cast(),
                            eb,
                        )
                    }
                })?;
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
            return Err(SiftError::Limit {
                msg: "scope summary packed section exceeds sub-chunk limit".to_owned(),
                detail: String::new(),
                hint: "Use fewer keys per member or cluster the scope.".to_owned(),
            });
        }
        let nsub = nsub64 as u32;
        let mut old_idx: Vec<CScopeSubChunk> = Vec::new();
        if old_nsub > 0 {
            old_idx.resize(old_nsub as usize, CScopeSubChunk::default());
            let ob = (old_nsub as usize) * size_of::<CScopeSubChunk>();
            crate::guard::host_try(|eb| {
                // SAFETY: guarded packed read into `old_idx`.
                unsafe {
                    sift_f2b_hook_ctree_packed_read(
                        old_ctree.cast(),
                        old_blob_off + 4,
                        ob as u64,
                        old_idx.as_mut_ptr().cast(),
                        eb,
                    )
                }
            })?;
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
                crate::guard::host_try(|eb| {
                    // SAFETY: guarded interrupt check.
                    unsafe { sift_host_check_interrupts(eb) }
                })?;
                let off = u64::from(i) * chunk_b;
                let len = chunk_b.min(raw_len - off) as usize;
                par_raw_read(raw_obj, start + off, &mut buf[..len])?;
                if crc32c(&buf[..len]) != old_idx[i as usize].crc {
                    same = false;
                    break;
                }
            }
            if same {
                // SAFETY: outputs are writable.
                unsafe {
                    *new_blob_off = old_blob_off;
                    *bytes_out = old_blob_len;
                }
                return Ok(());
            }
        }

        let idx_bytes = (nsub as usize) * size_of::<CScopeSubChunk>();
        let new_idx_ptr = host_palloc(idx_bytes, true)?.cast::<CScopeSubChunk>();
        // SAFETY: `new_idx_ptr` holds `nsub` writable entries.
        let new_idx = unsafe { slice::from_raw_parts_mut(new_idx_ptr, nsub as usize) };
        let (base_off, _, _, _) = super::scope_write_meta(out);
        crate::guard::host_try(|eb| {
            // SAFETY: guarded write of `nsub`.
            unsafe { sift_f2b_hook_scope_write(out, (&raw const nsub).cast(), 4, eb) }
        })?;
        let idx_off = base_off + 4;
        crate::guard::host_try(|eb| {
            // SAFETY: guarded write of zeroed index placeholder.
            unsafe { sift_f2b_hook_scope_write(out, new_idx_ptr.cast(), idx_bytes as u64, eb) }
        })?;

        // SAFETY: pure bound calculation.
        let cap = unsafe { sift_host_colz_bound(SIFT_CC_ALG_ZSTD, SIFT_SCOPE_CHUNK_BYTES) }
            .max(SIFT_SCOPE_CHUNK_BYTES);
        let wsubs = pack_slots(nsub, cap, false);
        // SAFETY: pure thread-count policy query.
        let nthreads = unsafe { sift_f2b_hook_pack_threads(wsubs) };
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
            crate::guard::host_try(|eb| {
                // SAFETY: guarded interrupt check.
                unsafe { sift_host_check_interrupts(eb) }
            })?;
            let off = u64::from(first) * chunk_b;
            let len = (u64::from(wsubs) * chunk_b).min(raw_len - off) as u32;
            par_raw_read(raw_obj, start + off, &mut raw[..len as usize])?;
            let wnsub = wsubs.min(nsub - first);
            let planes_ptr = if planes.is_empty() {
                ptr::null_mut()
            } else {
                planes.as_mut_ptr()
            };
            let mut w = PackWindow {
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
                next: AtomicU32::new(0),
                stop: AtomicBool::new(false),
            };
            run_pack_window(&mut w, nthreads.min(wnsub as i32))?;
            super::call_eb(|e| {
                // SAFETY: guarded interrupt check.
                unsafe { sift_host_check_interrupts(e) }
            })?;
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
                    let comp = sub.clen != 0;
                    let take = if comp { sub.clen } else { sub.len };
                    let src = if comp {
                        slots[i * cap..].as_ptr()
                    } else {
                        raw[i * SIFT_SCOPE_CHUNK_BYTES..].as_ptr()
                    };
                    new_idx[gi] = emit_sub(
                        out,
                        base_off,
                        ptr::null_mut(),
                        0,
                        src,
                        ptr::null_mut(),
                        take,
                        if comp && sub.planes {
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
        // SAFETY: writes outputs.
        unsafe {
            *patch = CScopeSubIndexPatch {
                idx_off,
                nsub,
                pad: 0,
                index: new_idx_ptr,
            };
            *bytes_out = end_len - base_off;
        }
        Ok(())
    })
}

/// Replaces `sift_scope_opt_copy_old_sub` (`src/col/f2/scope/pack_par.c`).
///
/// # Safety
/// All pointers must satisfy the C signature contract.
pub(crate) unsafe fn sift_rs_f2b_opt_copy_old_sub(
    old_ctree: *mut CScopeChunkReader,
    out: *mut c_void,
    ent: *mut CScopeOptSubEntry,
    old_ent: *const CScopeOptSubEntry,
    old_blob_off: u64,
    old_blob_len: u64,
    comp_buf: *mut *mut u8,
    comp_cap: *mut usize,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `old_ent` and `ent` are valid.
        let oe = unsafe { *old_ent };
        let clen = oe.comp_len & !SIFT_SCOPE_OPT_RAW_BIT;
        if clen == 0 || oe.blob_off + u64::from(clen) > old_blob_len {
            // SAFETY: `ok_out` is writable.
            unsafe { *ok_out = false };
            return Ok(());
        }
        let mut eb = SiftErrBuf::zeroed();
        // SAFETY: `comp_buf` and `comp_cap` are valid.
        let (buf_ref, cap_ref) = unsafe { (&mut *comp_buf, &mut *comp_cap) };
        if (clen as usize) > *cap_ref {
            let new_p = if (*buf_ref).is_null() {
                // SAFETY: guarded PG alloc.
                unsafe {
                    sift_host_alloc(
                        ptr::null_mut::<HostMemCtx>(),
                        ptr::null_mut(),
                        clen as usize,
                        8,
                        false,
                        &mut eb,
                    )
                }
            } else {
                // SAFETY: guarded PG realloc.
                unsafe {
                    sift_host_realloc((*buf_ref).cast(), ptr::null_mut(), clen as usize, &mut eb)
                }
            };
            if new_p.is_null() {
                return Err(SiftError::from_err_buf(SiftStatus::ErrOom, &eb));
            }
            *buf_ref = new_p.cast::<u8>();
            *cap_ref = clen as usize;
        }
        crate::guard::host_try(|eb| {
            // SAFETY: guarded packed read.
            unsafe {
                sift_f2b_hook_ctree_packed_read(
                    old_ctree.cast(),
                    old_blob_off + oe.blob_off,
                    u64::from(clen),
                    (*buf_ref).cast(),
                    eb,
                )
            }
        })?;
        crate::guard::host_try(|eb| {
            // SAFETY: guarded write.
            unsafe { sift_f2b_hook_scope_write(out, (*buf_ref).cast(), u64::from(clen), eb) }
        })?;
        // SAFETY: `ent` and `ok_out` are writable.
        unsafe {
            (*ent).comp_len = oe.comp_len;
            *ok_out = true;
        }
        Ok(())
    })
}

fn opt_try_cow_reuse(
    out: *mut c_void,
    base_off: u64,
    ent: &mut CScopeOptSubEntry,
    old_ent: CScopeOptSubEntry,
    old_blob_off: u64,
    old_blob_len: u64,
) -> Result<bool, SiftError> {
    let clen = old_ent.comp_len & !SIFT_SCOPE_OPT_RAW_BIT;
    let (mut cur_len, mut _hm, mut has_mark_reused, mut _rr) = (0u64, false, false, false);
    // SAFETY: reads `out` metadata.
    unsafe {
        sift_f2b_hook_write_meta(out, &mut cur_len, &mut _hm, &mut has_mark_reused, &mut _rr)
    };
    if !has_mark_reused || clen == 0 || old_ent.blob_off + u64::from(clen) > old_blob_len {
        return Ok(false);
    }
    let mut ok = false;
    crate::guard::host_try(|eb| {
        // SAFETY: guarded `mark_reused`.
        unsafe {
            sift_f2b_hook_write_mark_reused(
                out,
                old_blob_off + old_ent.blob_off,
                u64::from(clen),
                SEC_SCOPE_COW_CHUNK,
                &mut ok,
                eb,
            )
        }
    })?;
    if !ok {
        return Ok(false);
    }
    ent.crc = old_ent.crc;
    ent.blob_off = cur_len - base_off;
    ent.comp_len = old_ent.comp_len;
    // SAFETY: advances `out->len`.
    unsafe { sift_f2b_hook_write_add_len(out, u64::from(clen)) };
    Ok(true)
}

/// Replaces `sift_scope_pack_opt_subs` (`src/col/f2/scope/pack_par.c`).
///
/// # Safety
/// All non-optional pointers must satisfy the C signature contract.
pub(crate) unsafe fn sift_rs_f2b_pack_opt_subs(
    raw_obj: *const CSiftScopeSection,
    start: u64,
    raw_len: u64,
    opt_dir_ptr: *const CScopePackedRange,
    expect_magic: u32,
    level: i32,
    out: *mut c_void,
    old_ctree: *mut CScopeChunkReader,
    old_blob_off: u64,
    old_blob_len: u64,
    old_raw_off: u64,
    old_raw_len: u64,
    new_blob_off: *mut u64,
    patch: *mut CScopeSubIndexPatch,
    bytes_out: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let (mut base_off, mut has_mark, mut has_mark_reused, mut _rr) =
            (0u64, false, false, false);
        // SAFETY: reads `out->len` and clears outputs.
        unsafe {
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
        }
        if raw_len == 0 {
            return Ok(());
        }
        let mut eb = SiftErrBuf::zeroed();
        let fallback = |eb: &mut SiftErrBuf| -> Result<(), SiftError> {
            // SAFETY: delegates to our own `sift_rs_f2b_pack_or_reuse_subs`.
            let st = unsafe {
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
                    eb,
                )
            };
            status_to_err(st, eb)
        };
        let is_v2 = !opt_dir_ptr.is_null() && {
            // SAFETY: `opt_dir_ptr` is non-null.
            unsafe { (*opt_dir_ptr).raw_len >= 72 }
        };
        let max_sub = if is_v2 {
            SIFT_SCOPE_CHUNK_BYTES as u64
        } else {
            (SIFT_SCOPE_CHUNK_BYTES * 16) as u64
        };
        let (ft_nrestarts, ft_restarts_off, pay_end, restarts_abs) = if is_v2 {
            // SAFETY: `opt_dir_ptr` is non-null.
            let od = unsafe { *opt_dir_ptr };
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
            super::chunk_opt_pack::push_opt_blocks(&mut ents, lo, hi, max_sub);
        }
        if !is_v2 {
            super::chunk_opt_pack::push_opt_blocks(&mut ents, ft_restarts_off, raw_len, max_sub);
        }

        let mut old_cnt = 0u32;
        let mut old_ptr: *mut CScopeOptSubEntry = ptr::null_mut();
        crate::guard::host_try(|eb| {
            // SAFETY: reads old entries via our own function.
            unsafe {
                sift_rs_f2b_opt_read_old_ents(
                    old_ctree.cast(),
                    old_blob_off,
                    old_blob_len,
                    &mut old_cnt,
                    &mut old_ptr,
                    eb,
                )
            }
        })?;
        let mut old_ents: Vec<CScopeOptSubEntry> = Vec::new();
        if !old_ptr.is_null() && old_cnt > 0 {
            // SAFETY: `old_ptr` holds `old_cnt` entries.
            old_ents.extend_from_slice(unsafe { slice::from_raw_parts(old_ptr, old_cnt as usize) });
            // SAFETY: `old_ptr` came from `host_palloc`.
            unsafe { host_pfree(old_ptr.cast()) };
        }

        // SAFETY: reads `out->len` and writes marker.
        unsafe {
            sift_f2b_hook_write_meta(
                out,
                &mut base_off,
                &mut has_mark,
                &mut has_mark_reused,
                &mut _rr,
            )
        };
        let marker = SIFT_SCOPE_OPT_VAR_BIT;
        crate::guard::host_try(|eb| {
            // SAFETY: guarded write.
            unsafe { sift_f2b_hook_scope_write(out, (&raw const marker).cast(), 4, eb) }
        })?;

        let mut raw_buf: *mut u8 = ptr::null_mut();
        let mut raw_cap = 0usize;
        let mut comp_buf: *mut u8 = ptr::null_mut();
        let mut comp_cap = 0usize;

        for (i, ent) in ents.iter_mut().enumerate() {
            crate::guard::host_try(|eb| {
                // SAFETY: guarded interrupt check.
                unsafe { sift_host_check_interrupts(eb) }
            })?;
            let rlen = ent.raw_len;
            if has_mark_reused
                && let Some(&oe) = old_ents.get(i)
                && oe.raw_len == rlen
            {
                let mut same = false;
                crate::guard::host_try(|eb| {
                    // SAFETY: guarded `sift_scpool_same_source`.
                    unsafe {
                        sift_f2b_hook_scpool_same_source(
                            raw_obj,
                            start + ent.raw_off,
                            u64::from(rlen),
                            old_ctree.cast(),
                            old_raw_off + oe.raw_off,
                            &mut same,
                            eb,
                        )
                    }
                })?;
                if same && opt_try_cow_reuse(out, base_off, ent, oe, old_blob_off, old_blob_len)? {
                    continue;
                }
            }
            let mut crc = 0u32;
            crate::guard::host_try(|eb| {
                // SAFETY: calls our own `sift_rs_f2b_opt_prepare_sub`.
                unsafe {
                    sift_rs_f2b_opt_prepare_sub(
                        out,
                        base_off,
                        ent,
                        raw_obj,
                        start + ent.raw_off,
                        &mut raw_buf,
                        &mut raw_cap,
                        &mut crc,
                        eb,
                    )
                }
            })?;
            let mut reused = false;
            if let Some(&oe) = old_ents.get(i)
                && oe.raw_len == rlen
                && oe.crc == crc
            {
                if opt_try_cow_reuse(out, base_off, ent, oe, old_blob_off, old_blob_len)? {
                    continue;
                }
                crate::guard::host_try(|eb| {
                    // SAFETY: calls our own `sift_rs_f2b_opt_copy_old_sub`.
                    unsafe {
                        sift_rs_f2b_opt_copy_old_sub(
                            old_ctree,
                            out,
                            ent,
                            &raw const oe,
                            old_blob_off,
                            old_blob_len,
                            &mut comp_buf,
                            &mut comp_cap,
                            &mut reused,
                            eb,
                        )
                    }
                })?;
            }
            if !reused {
                crate::guard::host_try(|eb| {
                    // SAFETY: calls our own `sift_rs_f2b_opt_compress_sub`.
                    unsafe {
                        sift_rs_f2b_opt_compress_sub(
                            out,
                            ent,
                            raw_buf,
                            rlen,
                            level,
                            &mut comp_buf,
                            &mut comp_cap,
                            eb,
                        )
                    }
                })?;
            }
            let mut cur_len = 0u64;
            // SAFETY: reads `out->len`.
            unsafe {
                sift_f2b_hook_write_meta(
                    out,
                    &mut cur_len,
                    &mut has_mark,
                    &mut has_mark_reused,
                    &mut _rr,
                )
            };
            super::chunk_opt_pack::mark_opt_sub_range(out, base_off, ent.blob_off)?;
        }
        let cnt = ents.len() as u32;
        super::chunk_opt_pack::finish_opt_entries(out, &ents, cnt)?;
        // SAFETY: frees PG-allocated scratch buffers.
        unsafe {
            host_pfree(raw_buf.cast());
            host_pfree(comp_buf.cast());
        }
        let mut final_len = 0u64;
        // SAFETY: reads `out->len` and writes `bytes_out`.
        unsafe {
            sift_f2b_hook_write_meta(
                out,
                &mut final_len,
                &mut has_mark,
                &mut has_mark_reused,
                &mut _rr,
            );
            *bytes_out = final_len - base_off;
        }
        Ok(())
    })
}
