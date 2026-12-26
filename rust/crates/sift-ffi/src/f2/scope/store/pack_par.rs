//! Parallel chunk packing workers and core sub-chunk packers replacing the first
//! half of `src/col/f2/scope/pack_par.c`.

use core::ffi::c_void;
use core::mem::size_of;
use core::ptr;
use core::slice;
use core::sync::atomic::{AtomicBool, AtomicU32, Ordering};

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_scope_store::chunk_wire::{SIFT_SCOPE_CHUNK_BYTES, SIFT_SCOPE_SUB_PLANES};
use sift_f2_wire::page::crc32c;
use sift_host::SiftError;

use super::chunk_pack::sift_scope_chunk_planes;
use super::chunk_part_pack::{sift_f2b_hook_chunk_raw_read, sift_f2b_hook_write_mark};
use super::chunk_planes_io::{sift_f2b_hook_scope_write, sift_f2b_hook_write_meta};
use super::chunk_tree_types::{CScopeChunkReader, CScopeSubChunk, CScopeSubIndexPatch};
use super::{CScopePlaneSpan, CSiftScopeSection, MAX_ALLOC_SIZE, SEC_SCOPE_COW_CHUNK, host_palloc};
use crate::c_host::{
    sift_host_check_interrupts, sift_host_colz_bound, sift_host_interrupt_pending,
    sift_host_zstd_compress,
};
use crate::ffi_guard;

pub(crate) use sift_abi::format::SIFT_CC_ALG_ZSTD;
pub(crate) const SIFT_SCOPE_PACK_WINDOW_MAX: usize = 64 << 20;

pub(crate) use super::pg_leaf::sift_f2b_hook_ctree_packed_read;
pub(crate) use super::pg_leaf::sift_f2b_hook_log_pub_live;
pub(crate) use super::pg_leaf::sift_pg_pack_budget as sift_f2b_hook_pack_budget;
pub(crate) use super::pg_leaf::sift_pg_pack_threads as sift_f2b_hook_pack_threads;
pub(crate) use super::pg_leaf::sift_pg_par_pool_run as sift_f2b_hook_par_pool_run;

#[inline]
pub(crate) fn par_raw_read(
    s: *const CSiftScopeSection,
    off: u64,
    dst: &mut [u8],
) -> Result<(), SiftError> {
    if dst.is_empty() {
        return Ok(());
    }
    // SAFETY: `s` is a valid `const SiftScopeSection *`.
    let sec = unsafe { &*s };
    if !sec.p.is_null() {
        // SAFETY: `sec.p` covers `off..off+dst.len()`.
        unsafe { ptr::copy_nonoverlapping(sec.p.add(off as usize), dst.as_mut_ptr(), dst.len()) };
        return Ok(());
    }
    crate::guard::host_try(|eb| {
        // SAFETY: guarded raw read inside `SIFT_HOST_TRY`.
        unsafe {
            sift_f2b_hook_chunk_raw_read(s, off, dst.len() as u64, dst.as_mut_ptr().cast(), eb)
        }
    })
}

#[derive(Copy, Clone, Default)]
pub(crate) struct PackedSub {
    pub(crate) len: u32,
    pub(crate) clen: u32,
    pub(crate) crc: u32,
    pub(crate) planes: bool,
    pub(crate) reused: bool,
}

pub(crate) struct PackWindow {
    pub(crate) raw: *const u8,
    pub(crate) start: u64,
    pub(crate) len: u32,
    pub(crate) nsub: u32,
    pub(crate) spans: *const CScopePlaneSpan,
    pub(crate) nspans: u32,
    pub(crate) old_idx: *const CScopeSubChunk,
    pub(crate) old_nsub: u32,
    pub(crate) base_sub: u32,
    pub(crate) old_raw_len: u64,
    pub(crate) old_blob_len: u64,
    pub(crate) slots: *mut u8,
    pub(crate) cap: usize,
    pub(crate) planes: *mut u8,
    pub(crate) level: i32,
    pub(crate) subs: *mut PackedSub,
    pub(crate) next: AtomicU32,
    pub(crate) stop: AtomicBool,
}

#[inline]
pub(crate) fn queue_next(next: &AtomicU32, stop: &AtomicBool, n: u32, thread: i32) -> Option<u32> {
    if stop.load(Ordering::Relaxed) {
        return None;
    }
    // SAFETY: single volatile load on leader thread (`thread == 0`).
    if thread == 0 && unsafe { sift_host_interrupt_pending() } {
        stop.store(true, Ordering::Relaxed);
        return None;
    }
    let i = next.fetch_add(1, Ordering::Relaxed);
    (i < n).then_some(i)
}

unsafe fn pack_one(w: &PackWindow, thread: i32, i: u32) {
    let chunk_b = SIFT_SCOPE_CHUNK_BYTES as u32;
    let off = i * chunk_b;
    let len = chunk_b.min(w.len - off);
    // SAFETY: `w.raw` covers `off..off+len`.
    let raw_ptr = unsafe { w.raw.add(off as usize) };
    // SAFETY: `raw_ptr` covers `len` readable bytes.
    let raw_slice = unsafe { slice::from_raw_parts(raw_ptr, len as usize) };
    let crc = crc32c(raw_slice);

    if !w.old_idx.is_null() {
        let g = w.base_sub + i;
        if g < w.old_nsub {
            // SAFETY: `g < w.old_nsub`.
            let oent = unsafe { *w.old_idx.add(g as usize) };
            let old_sub_off = u64::from(g) * u64::from(chunk_b);
            let old_sub_raw = if old_sub_off < w.old_raw_len {
                u64::from(chunk_b).min(w.old_raw_len - old_sub_off) as u32
            } else {
                0
            };
            let old_packed = oent.len & !SIFT_SCOPE_SUB_PLANES;
            if (oent.len & SIFT_SCOPE_SUB_PLANES) == 0
                && old_sub_raw == len
                && oent.crc == crc
                && old_packed > 0
                && old_packed <= len
                && oent.off <= w.old_blob_len
                && u64::from(old_packed) <= w.old_blob_len - oent.off
            {
                // SAFETY: `i < w.nsub` and each thread claims a distinct `i`.
                unsafe {
                    *w.subs.add(i as usize) = PackedSub {
                        len,
                        clen: old_packed,
                        crc,
                        planes: false,
                        reused: true,
                    };
                }
                return;
            }
        }
    }

    let planes_ptr = if w.planes.is_null() {
        ptr::null_mut()
    } else {
        // SAFETY: per-thread scratch slice of `SIFT_SCOPE_CHUNK_BYTES`.
        unsafe { w.planes.add((thread as usize) * SIFT_SCOPE_CHUNK_BYTES) }
    };
    let transposed = w.nspans > 0 && {
        // SAFETY: `planes_ptr`, `raw_ptr`, and `w.spans` are valid.
        unsafe {
            sift_scope_chunk_planes(
                planes_ptr,
                raw_ptr,
                w.start + u64::from(off),
                len,
                w.spans,
                w.nspans,
                true,
            )
        }
    };
    let src_ptr = if transposed {
        planes_ptr.cast_const()
    } else {
        raw_ptr
    };
    let mut clen = 0usize;
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: per-item output slot `w.slots + i * w.cap` of size `w.cap`.
    let zst = unsafe {
        sift_host_zstd_compress(
            src_ptr,
            len as usize,
            w.level,
            w.slots.add((i as usize) * w.cap),
            w.cap,
            &mut clen,
            &mut eb,
        )
    };
    let out_clen = if zst == SiftStatus::Ok && clen > 0 && clen < len as usize {
        clen as u32
    } else {
        0
    };
    // SAFETY: `i < w.nsub` and each thread claims a distinct `i`.
    unsafe {
        *w.subs.add(i as usize) = PackedSub {
            len,
            clen: out_clen,
            crc,
            planes: transposed,
            reused: false,
        };
    }
}

unsafe extern "C" fn pack_stop_cb(arg: *mut c_void) {
    // SAFETY: `arg` points to live `PackWindow`.
    let w = unsafe { &*(arg.cast::<PackWindow>()) };
    w.stop.store(true, Ordering::Relaxed);
}

unsafe extern "C" fn pack_loop_cb(thread: i32, arg: *mut c_void) {
    // SAFETY: `arg` points to live `PackWindow`.
    let w = unsafe { &*(arg.cast::<PackWindow>()) };
    while let Some(i) = queue_next(&w.next, &w.stop, w.nsub, thread) {
        // SAFETY: `i < w.nsub` claimed exclusively by this thread.
        unsafe { pack_one(w, thread, i) };
    }
}

pub(crate) fn pack_slots(count: u32, cap: usize, planes: bool) -> u32 {
    let budget = sift_f2b_hook_pack_budget().min(SIFT_SCOPE_PACK_WINDOW_MAX);
    let slot = cap + size_of::<PackedSub>() + SIFT_SCOPE_CHUNK_BYTES * if planes { 2 } else { 1 };
    (count as usize).min((budget / slot).max(1)) as u32
}

pub(crate) fn run_pack_window(w: &mut PackWindow, nthreads: i32) -> Result<(), SiftError> {
    w.next.store(0, Ordering::Relaxed);
    w.stop.store(false, Ordering::Relaxed);
    if nthreads <= 1 {
        // SAFETY: runs single-threaded on leader (`thread = 0`).
        unsafe { pack_loop_cb(0, (w as *mut PackWindow).cast()) };
        return Ok(());
    }
    crate::guard::host_try(|eb| {
        // SAFETY: guarded `sift_par_pool_start` + `pack_loop_cb(0)` + `sift_par_pool_drain`.
        unsafe {
            sift_f2b_hook_par_pool_run(
                nthreads,
                pack_loop_cb,
                pack_stop_cb,
                (w as *mut PackWindow).cast(),
                eb,
            )
        }
    })
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn emit_sub(
    out: *mut c_void,
    base_off: u64,
    old_ctree: *mut CScopeChunkReader,
    old_off: u64,
    src: *const u8,
    fallback_buf: *mut u8,
    take: u32,
    flags: u32,
    crc: u32,
) -> Result<CScopeSubChunk, SiftError> {
    let (mut sub_abs_off, mut has_mark, mut has_mark_reused, mut _rr) = (0u64, false, false, false);
    // SAFETY: reads `out` metadata.
    unsafe {
        sift_f2b_hook_write_meta(
            out,
            &mut sub_abs_off,
            &mut has_mark,
            &mut has_mark_reused,
            &mut _rr,
        );
    }
    if !old_ctree.is_null()
        && has_mark_reused
        && take > 0
        && super::scope_write_try_mark_reused(out, old_off, u64::from(take), SEC_SCOPE_COW_CHUNK)?
    {
        return Ok(CScopeSubChunk {
            off: sub_abs_off - base_off,
            len: take | flags,
            crc,
        });
    }
    let mut write_src = src;
    if write_src.is_null() && !old_ctree.is_null() && take > 0 {
        crate::guard::host_try(|eb| {
            // SAFETY: guarded packed read into `fallback_buf`.
            unsafe {
                sift_f2b_hook_ctree_packed_read(
                    old_ctree.cast(),
                    old_off,
                    u64::from(take),
                    fallback_buf.cast(),
                    eb,
                )
            }
        })?;
        write_src = fallback_buf.cast_const();
    }
    if take > 0 {
        crate::guard::host_try(|eb| {
            // SAFETY: guarded write.
            unsafe { sift_f2b_hook_scope_write(out, write_src.cast(), u64::from(take), eb) }
        })?;
        if has_mark {
            crate::guard::host_try(|eb| {
                // SAFETY: guarded `mark`.
                unsafe {
                    sift_f2b_hook_write_mark(
                        out,
                        sub_abs_off,
                        u64::from(take),
                        SEC_SCOPE_COW_CHUNK,
                        eb,
                    )
                }
            })?;
        }
    }
    Ok(CScopeSubChunk {
        off: sub_abs_off - base_off,
        len: take | flags,
        crc,
    })
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn pack_subs_core(
    raw_obj: *const CSiftScopeSection,
    start: u64,
    raw_len: u64,
    spans: *const CScopePlaneSpan,
    nspans: u32,
    level: i32,
    mut vec_out: Option<&mut Vec<u8>>,
    wr_out: *mut c_void,
    raw_crc_out: *mut u32,
    patch: *mut CScopeSubIndexPatch,
) -> Result<u64, SiftError> {
    let chunk_b = SIFT_SCOPE_CHUNK_BYTES as u64;
    let nsub64 = if raw_len == 0 {
        0
    } else {
        raw_len.div_ceil(chunk_b)
    };
    if nsub64 > (MAX_ALLOC_SIZE / size_of::<CScopeSubChunk>()) as u64 {
        return Err(SiftError::Limit {
            msg: "scope summary packed section exceeds sub-chunk limit".to_owned(),
            detail: String::new(),
            hint: "Use fewer keys per member or cluster the scope.".to_owned(),
        });
    }
    let nsub = nsub64 as u32;
    // SAFETY: pure bound calculation.
    let cap = unsafe { sift_host_colz_bound(SIFT_CC_ALG_ZSTD, SIFT_SCOPE_CHUNK_BYTES) }
        .max(SIFT_SCOPE_CHUNK_BYTES);
    let wsubs = pack_slots(nsub.max(1), cap, nspans > 0);
    // SAFETY: pure thread-count policy query.
    let nthreads = unsafe { sift_f2b_hook_pack_threads(wsubs) };
    let idx_bytes = (nsub.max(1) as usize) * size_of::<CScopeSubChunk>();
    let index_ptr = host_palloc(idx_bytes, true)?.cast::<CScopeSubChunk>();
    // SAFETY: `index_ptr` has `nsub.max(1)` writable entries.
    let index = unsafe { slice::from_raw_parts_mut(index_ptr, nsub.max(1) as usize) };

    let mut raw = vec![0u8; (wsubs as usize) * SIFT_SCOPE_CHUNK_BYTES];
    let mut slots = vec![0u8; (wsubs as usize) * cap];
    let mut planes = if nspans > 0 {
        vec![0u8; (nthreads.max(1) as usize) * SIFT_SCOPE_CHUNK_BYTES]
    } else {
        Vec::new()
    };
    let mut subs = vec![PackedSub::default(); wsubs as usize];
    let want_full_crc = !raw_crc_out.is_null() && nsub > 1;
    let mut full_raw: Vec<u8> = if want_full_crc {
        Vec::with_capacity(raw_len as usize)
    } else {
        Vec::new()
    };

    let (base_off, idx_off): (u64, u64);
    let mut si_len = 0u64;
    if !wr_out.is_null() {
        let (mut cur, mut _a, mut _b, mut _c) = (0u64, false, false, false);
        // SAFETY: reads `wr_out->len`.
        unsafe { sift_f2b_hook_write_meta(wr_out, &mut cur, &mut _a, &mut _b, &mut _c) };
        base_off = cur;
        crate::guard::host_try(|eb| {
            // SAFETY: guarded write of `nsub`.
            unsafe { sift_f2b_hook_scope_write(wr_out, (&raw const nsub).cast(), 4, eb) }
        })?;
        idx_off = base_off + 4;
        if nsub > 0 {
            crate::guard::host_try(|eb| {
                // SAFETY: guarded write of zeroed index placeholder.
                unsafe {
                    sift_f2b_hook_scope_write(
                        wr_out,
                        index_ptr.cast(),
                        u64::from(nsub) * (size_of::<CScopeSubChunk>() as u64),
                        eb,
                    )
                }
            })?;
        }
    } else {
        base_off = 0;
        let init_bytes = 4u64 + u64::from(nsub) * (size_of::<CScopeSubChunk>() as u64);
        if init_bytes >= MAX_ALLOC_SIZE as u64 {
            return Err(SiftError::Limit {
                msg: "scope summary packed blob exceeds 1 GiB limit".to_owned(),
                detail: String::new(),
                hint: "Use fewer keys per member or cluster the scope.".to_owned(),
            });
        }
        if let Some(v) = vec_out.as_deref_mut() {
            v.clear();
            v.extend_from_slice(&nsub.to_ne_bytes());
            v.resize(init_bytes as usize, 0);
        }
        idx_off = 4;
        si_len = init_bytes;
    }

    let mut first = 0u32;
    while first < nsub {
        crate::guard::host_try(|eb| {
            // SAFETY: guarded interrupt check.
            unsafe { sift_host_check_interrupts(eb) }
        })?;
        let off = u64::from(first) * chunk_b;
        let len = (u64::from(wsubs) * chunk_b).min(raw_len - off) as u32;
        par_raw_read(raw_obj, start + off, &mut raw[..len as usize])?;
        if want_full_crc {
            full_raw.extend_from_slice(&raw[..len as usize]);
        }
        let wnsub = wsubs.min(nsub - first);
        let mut w = PackWindow {
            raw: raw.as_ptr(),
            start: start + off,
            len,
            nsub: wnsub,
            spans,
            nspans,
            old_idx: ptr::null(),
            old_nsub: 0,
            base_sub: 0,
            old_raw_len: 0,
            old_blob_len: 0,
            slots: slots.as_mut_ptr(),
            cap,
            planes: if planes.is_empty() {
                ptr::null_mut()
            } else {
                planes.as_mut_ptr()
            },
            level,
            subs: subs.as_mut_ptr(),
            next: AtomicU32::new(0),
            stop: AtomicBool::new(false),
        };
        run_pack_window(&mut w, nthreads.min(wnsub as i32))?;
        crate::guard::host_try(|eb| {
            // SAFETY: guarded interrupt check.
            unsafe { sift_host_check_interrupts(eb) }
        })?;
        for (i, sub) in subs.iter().enumerate().take(wnsub as usize) {
            let compressed = sub.clen != 0;
            let take = if compressed { sub.clen } else { sub.len };
            let src = if compressed {
                slots[i * cap..].as_ptr()
            } else {
                raw[i * SIFT_SCOPE_CHUNK_BYTES..].as_ptr()
            };
            let sub_off = if !wr_out.is_null() {
                let (mut cur, mut _a, mut _b, mut _c) = (0u64, false, false, false);
                // SAFETY: reads `wr_out->len`.
                unsafe { sift_f2b_hook_write_meta(wr_out, &mut cur, &mut _a, &mut _b, &mut _c) };
                cur - base_off
            } else {
                si_len
            };
            index[(first as usize) + i] = CScopeSubChunk {
                off: sub_off,
                len: take
                    | if compressed && sub.planes {
                        SIFT_SCOPE_SUB_PLANES
                    } else {
                        0
                    },
                crc: sub.crc,
            };
            if !wr_out.is_null() {
                crate::guard::host_try(|eb| {
                    // SAFETY: guarded write.
                    unsafe { sift_f2b_hook_scope_write(wr_out, src.cast(), u64::from(take), eb) }
                })?;
            } else {
                if si_len + u64::from(take) >= MAX_ALLOC_SIZE as u64 {
                    return Err(SiftError::Limit {
                        msg: "scope summary packed blob exceeds 1 GiB limit".to_owned(),
                        detail: String::new(),
                        hint: "Use fewer keys per member or cluster the scope.".to_owned(),
                    });
                }
                if let Some(v) = vec_out.as_deref_mut() {
                    // SAFETY: `src` points to `take` readable bytes in `slots` or `raw`.
                    v.extend_from_slice(unsafe { slice::from_raw_parts(src, take as usize) });
                }
                si_len += u64::from(take);
            }
        }
        first += wsubs;
    }

    if !raw_crc_out.is_null() {
        let crc_val = if nsub == 1 {
            index[0].crc
        } else if nsub == 0 {
            crc32c(&[])
        } else {
            crc32c(&full_raw)
        };
        // SAFETY: `raw_crc_out` is writable.
        unsafe { *raw_crc_out = crc_val };
    }
    // SAFETY: optional SIFT_TESTING debug log hook.
    unsafe { sift_f2b_hook_log_pub_live() };
    if !wr_out.is_null() {
        if nsub > 0 {
            // SAFETY: `patch` is writable.
            unsafe {
                *patch = CScopeSubIndexPatch {
                    idx_off,
                    nsub,
                    pad: 0,
                    index: index_ptr,
                };
            }
        } else {
            // SAFETY: `patch` is writable and `index_ptr` came from `host_palloc`.
            unsafe {
                *patch = CScopeSubIndexPatch::default();
                super::host_pfree(index_ptr.cast());
            }
        }
        let (mut end_len, mut _a, mut _b, mut _c) = (0u64, false, false, false);
        // SAFETY: reads `wr_out->len`.
        unsafe { sift_f2b_hook_write_meta(wr_out, &mut end_len, &mut _a, &mut _b, &mut _c) };
        return Ok(end_len - base_off);
    }
    if nsub > 0
        && let Some(v) = vec_out.as_deref_mut()
    {
        let ib = (nsub as usize) * size_of::<CScopeSubChunk>();
        // SAFETY: `index_ptr` holds `nsub` initialized `CScopeSubChunk` records.
        let src = unsafe { slice::from_raw_parts(index_ptr.cast::<u8>(), ib) };
        v[(idx_off as usize)..(idx_off as usize) + ib].copy_from_slice(src);
    }
    // SAFETY: `index_ptr` came from `host_palloc`.
    unsafe { super::host_pfree(index_ptr.cast()) };
    Ok(si_len)
}

/// Replaces `sift_scope_pack_subs_to` (`src/col/f2/scope/pack_par.c`).
///
/// # Safety
/// All non-optional pointers must satisfy the C signature contract.
pub(crate) unsafe fn sift_rs_f2b_pack_subs_to(
    raw_obj: *const CSiftScopeSection,
    start: u64,
    raw_len: u64,
    spans: *const CScopePlaneSpan,
    nspans: u32,
    level: i32,
    out: *mut c_void,
    raw_crc_out: *mut u32,
    patch: *mut CScopeSubIndexPatch,
    plen_out: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let plen = pack_subs_core(
            raw_obj,
            start,
            raw_len,
            spans,
            nspans,
            level,
            None,
            out,
            raw_crc_out,
            patch,
        )?;
        // SAFETY: `plen_out` is writable.
        unsafe { *plen_out = plen };
        Ok(())
    })
}

/// Replaces `sift_scope_pack_par_ready` (`src/col/f2/scope/pack_par.c`).
pub(crate) fn sift_scope_pack_par_ready(nitems: u32) -> bool {
    // SAFETY: pure thread-count policy query.
    unsafe { sift_f2b_hook_pack_threads(nitems) >= 2 }
}
