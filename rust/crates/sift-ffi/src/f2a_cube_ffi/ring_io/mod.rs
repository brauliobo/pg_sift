//! Live Rust replacement for `src/col/f2/cube/ring_io.c`.
//!
//! Block-compressed `SEC_SCOPE_TOPK` ring section writer, block reader with
//! 8-slot LRU cache, lazy fence loader, and block-append refresher.

use core::ffi::{c_char, c_void};
use core::mem::size_of;
use core::ptr;
use core::slice;

use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};

use crate::c_host::sift_host_colz_available;
use crate::f2a_cube_ffi::abi::{
    SIFT_L2_HAS_TOPK, SIFT_SCOPE_KEY_BLOCK, SIFT_SCOPE_TOPK_CAP, SIFT_SCOPE_TOPK_LZ4_MIN_PCT,
    SIFT_SEC_LZ4, SIFT_SEC_TOPK_BLOCKS, SIFT_SEC_TOPK_BLOCKS64, SiftKeyRecC, SiftScopeNewestC,
    SiftScopeSectionC, SiftScopeTopKBlock64C, SiftScopeTopKBlockC, SiftScopeTopKEntryWideC,
    SiftTopKHeapC, StringInfoDataC, sift_f2a_allocset_create, sift_f2a_bytes_read,
    sift_f2a_bytes_view, sift_f2a_mcxt_delete, sift_f2a_meta_topk_get, sift_f2a_meta_topk_set,
    sift_f2a_ring_count, sift_f2a_ring_offset, sift_f2a_ring_start, sift_f2a_rings_bytes,
    sift_f2a_scope_stream_range, sift_f2a_scope_topk_get_ring, sift_f2a_scope_write,
    sift_f2a_topk_read, sift_f2a_topk_read_blocks_fn, sift_f2a_write_len,
};
use crate::f2a_cube_ffi::heap::sift_rs_f2a_topk_write;
use crate::f2a_cube_ffi::wire::{
    SIFT_CC_ALG_LZ4, lz4_decompress_exact, lz4_try_compress, require_lz4, scope_inner_lz4,
};
use crate::f2a_cube_ffi::{palloc, palloc_in, pfree, regrow_in, set_err};
use crate::flip5_agg_exec::sift_host_current_mcxt;

pub(crate) mod blocks;

pub use blocks::{
    sift_rs_f2a_scope_topk_append_blocks, sift_rs_f2a_scope_topk_can_append,
    sift_rs_f2a_scope_topk_open_blocks, sift_rs_f2a_scope_topk_read_blocks,
};

const TOPK_CACHE_SLOTS: usize = 8;

#[repr(C)]
#[derive(Copy, Clone, Debug)]
struct TopKCache {
    block: u32,
    used: u64,
    raw: *mut u8,
    cap: usize,
}

#[repr(C)]
#[derive(Debug)]
struct TopKBlocks {
    disk: SiftScopeSectionC,
    cx: *mut HostMemCtx,
    parent_cx: *mut HostMemCtx,
    meta: *mut c_void,
    count: u32,
    cap: u32,
    wide: bool,
    loaded: bool,
    clock: u64,
    fences: *mut SiftScopeTopKBlock64C,
    cache: [TopKCache; TOPK_CACHE_SLOTS],
}

unsafe fn put_ring_as(
    out: &mut Vec<u8>,
    rec: &SiftKeyRecC,
    wide: bool,
    nrings: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: allocates tiny temp StringInfo for `sift_rs_f2a_topk_write`.
    let si_data = unsafe { palloc(1024, false) }.cast::<c_char>();
    let mut si = StringInfoDataC {
        data: si_data,
        len: 0,
        maxlen: 1024,
        cursor: 0,
    };
    // SAFETY: NUL-terminates empty StringInfo.
    unsafe { *si_data = 0 };
    for r in 0..nrings {
        let mut e = [SiftScopeNewestC::default(); SIFT_SCOPE_TOPK_CAP as usize];
        // SAFETY: queries ring count.
        let mut n = unsafe { sift_f2a_ring_count(&rec.root, r) };
        if !rec.from.is_null() {
            // SAFETY: reads ring from base summary.
            let st = unsafe {
                sift_f2a_scope_topk_get_ring(rec.from, &rec.root, r, e.as_mut_ptr(), &mut n, err)
            };
            if !st.is_ok() {
                // SAFETY: frees temp StringInfo.
                unsafe { pfree(si.data.cast::<c_void>()) };
                return st;
            }
        } else {
            // SAFETY: computes ring start offset and decodes entries.
            let start = unsafe { sift_f2a_ring_start(&rec.root, r, rec.topk_wide) };
            // SAFETY: decodes `n` ring entries.
            let st = unsafe {
                sift_f2a_topk_read(
                    rec.topk.add(start as usize),
                    n,
                    rec.topk_wide,
                    e.as_mut_ptr(),
                    err,
                )
            };
            if !st.is_ok() {
                // SAFETY: frees temp StringInfo.
                unsafe { pfree(si.data.cast::<c_void>()) };
                return st;
            }
        }
        let h = SiftTopKHeapC {
            n,
            cap: 0,
            depth: 0,
            dropped: false,
            invalid: false,
            excl_bits: 0,
            e: e.as_mut_ptr(),
            order: ptr::null(),
        };
        si.len = 0;
        let mut wn = 0u32;
        // SAFETY: serializes ring entries into `si`.
        let st = unsafe {
            sift_rs_f2a_topk_write(
                &h,
                wide,
                ptr::from_mut(&mut si).cast::<c_void>(),
                &mut wn,
                err,
            )
        };
        if !st.is_ok() {
            // SAFETY: frees temp StringInfo.
            unsafe { pfree(si.data.cast::<c_void>()) };
            return st;
        }
        if si.len > 0 {
            // SAFETY: `si.data` spans `si.len` bytes.
            out.extend_from_slice(unsafe {
                slice::from_raw_parts(si.data.cast::<u8>(), si.len as usize)
            });
        }
    }
    // SAFETY: frees temp StringInfo.
    unsafe { pfree(si.data.cast::<c_void>()) };
    SiftStatus::Ok
}

fn pack_block_vec(
    block: &mut Vec<u8>,
    legacy: bool,
    err: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    let raw_len = block.len() as u64;
    if raw_len > u64::from(u32::MAX) {
        return Err(set_err(
            err,
            SiftStatus::ErrInvariant,
            "scope object: rings exceed 4 GiB block limit",
        ));
    }
    if raw_len > 0
        && (!legacy || raw_len <= 64 * 1024)
        && scope_inner_lz4()
        && let Some(packed) = lz4_try_compress(block)
    {
        let overhead = if legacy { 4u64 } else { 0u64 };
        if (packed.len() as u64 + overhead) * 100 <= raw_len * (100 - SIFT_SCOPE_TOPK_LZ4_MIN_PCT) {
            let raw32 = raw_len as u32;
            block.clear();
            if legacy {
                block.extend_from_slice(&raw32.to_ne_bytes());
            }
            block.extend_from_slice(&packed);
            return Ok(true);
        }
    }
    Ok(false)
}

unsafe fn write_block_vec(
    out: &mut Vec<u8>,
    raw_off: u64,
    recs: &mut [SiftKeyRecC],
    nrings: u32,
    wide: bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    for rec in recs.iter_mut() {
        if (rec.root.flags & SIFT_L2_HAS_TOPK) == 0 {
            continue;
        }
        // SAFETY: queries ring byte length.
        let bytes = unsafe { sift_f2a_rings_bytes(&rec.root, nrings, wide) };
        let off = raw_off + out.len() as u64;
        if rec.topk_wide != wide {
            // SAFETY: re-encodes ring at target width.
            crate::try_status!(unsafe { put_ring_as(out, rec, wide, nrings, err) });
        } else if !rec.from.is_null() {
            // SAFETY: queries `from->topk`.
            let blocks::MetaTopkGet {
                topk: from_topk, ..
            } = unsafe { blocks::meta_topk_get(rec.from) };
            // SAFETY: computes ring offset in `from->topk`.
            let roff = unsafe { sift_f2a_ring_offset(&rec.root) };
            let old_len = out.len();
            out.resize(old_len + bytes as usize, 0);
            if bytes > 0 {
                // SAFETY: reads bytes from `from->topk`.
                crate::try_status!(unsafe {
                    sift_f2a_bytes_read(
                        ptr::from_ref(&from_topk).cast::<c_void>(),
                        roff,
                        u64::from(bytes),
                        out.as_mut_ptr().add(old_len).cast::<c_void>(),
                        err,
                    )
                });
            }
        } else if bytes > 0 {
            // SAFETY: `rec.topk` spans `bytes` bytes.
            out.extend_from_slice(unsafe {
                slice::from_raw_parts(rec.topk.cast::<u8>(), bytes as usize)
            });
        }
        rec.root.topk_off = off as u32;
        rec.root.reserved0 = (off >> 32) as u32;
    }
    SiftStatus::Ok
}

/// FFI entrypoint for `sift_scope_topk_write`.
///
/// # Safety
/// `out`, `recs`, and `flags_out` must be valid.
pub unsafe extern "C" fn sift_rs_f2a_scope_topk_write(
    out: *mut c_void,
    recs: *mut SiftKeyRecC,
    nrecs: u32,
    nrings: u32,
    wide: bool,
    flags_out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let n = nrecs.div_ceil(SIFT_SCOPE_KEY_BLOCK);
    // SAFETY: reads starting write offset.
    let start = unsafe { sift_f2a_write_len(out) };
    let rec_sl = if nrecs == 0 {
        &mut [][..]
    } else {
        // SAFETY: `recs` has `nrecs` entries.
        unsafe { slice::from_raw_parts_mut(recs, nrecs as usize) }
    };
    let mut block = Vec::new();
    if n <= 1 {
        // SAFETY: encodes single block.
        crate::try_status!(unsafe { write_block_vec(&mut block, 0, rec_sl, nrings, wide, err) });
        let lz4 = match pack_block_vec(&mut block, true, err) {
            Ok(v) => v,
            Err(st) => return st,
        };
        // SAFETY: writes block bytes.
        let st = unsafe { crate::f2a_cube_ffi::write_bytes_st(out, &block, err) };
        if st.is_ok() {
            // SAFETY: `flags_out` is valid.
            unsafe { *flags_out = if lz4 { SIFT_SEC_LZ4 } else { 0 } };
        }
        return st;
    }
    let mut dir = vec![SiftScopeTopKBlock64C::default(); n as usize + 1];
    let mut raw = 0u64;
    for i in 0..n {
        let first = (i * SIFT_SCOPE_KEY_BLOCK) as usize;
        let cnt = (nrecs as usize - first).min(SIFT_SCOPE_KEY_BLOCK as usize);
        // SAFETY: reads current write offset.
        let stored_off = unsafe { sift_f2a_write_len(out) } - start;
        dir[i as usize] = SiftScopeTopKBlock64C {
            raw_off: raw,
            stored_off,
        };
        block.clear();
        // SAFETY: writes key block `i`.
        crate::try_status!(unsafe {
            write_block_vec(
                &mut block,
                raw,
                &mut rec_sl[first..first + cnt],
                nrings,
                wide,
                err,
            )
        });
        raw += block.len() as u64;
        if let Err(st) = pack_block_vec(&mut block, false, err) {
            return st;
        }
        // SAFETY: writes compressed/raw block bytes.
        crate::try_status!(unsafe { crate::f2a_cube_ffi::write_bytes_st(out, &block, err) });
    }
    // SAFETY: reads final write offset.
    let end_stored = unsafe { sift_f2a_write_len(out) } - start;
    dir[n as usize] = SiftScopeTopKBlock64C {
        raw_off: raw,
        stored_off: end_stored,
    };
    let mut flags = 0u32;
    // SAFETY: writes 32-bit or 64-bit block fence table.
    crate::try_status!(unsafe { blocks::write_topk_fences_dir(out, &dir, &mut flags, err) });
    // SAFETY: `flags_out` is valid.
    unsafe { *flags_out = flags };
    SiftStatus::Ok
}

unsafe fn unpack_block(
    b: &mut TopKBlocks,
    i: u32,
    stored: u32,
    raw: u32,
    err: *mut SiftErrBuf,
) -> Result<*mut u8, SiftStatus> {
    let mut victim = 0usize;
    for s in 0..TOPK_CACHE_SLOTS {
        if b.cache[s].used != 0 && b.cache[s].block == i {
            b.clock += 1;
            b.cache[s].used = b.clock;
            return Ok(b.cache[s].raw);
        }
        if b.cache[s].used < b.cache[victim].used {
            victim = s;
        }
    }
    let mut owned: *mut c_char = ptr::null_mut();
    let mut packed: *const c_char = ptr::null();
    // SAFETY: `i < b.count`.
    let stored_off = unsafe { (*b.fences.add(i as usize)).stored_off };
    // SAFETY: views compressed block bytes.
    let st = unsafe {
        sift_f2a_bytes_view(
            ptr::from_ref(&b.disk).cast::<c_void>(),
            stored_off,
            u64::from(stored),
            &mut owned,
            &mut packed,
            err,
        )
    };
    if !st.is_ok() {
        return Err(st);
    }
    let st = require_lz4(err);
    if !st.is_ok() {
        if !owned.is_null() {
            // SAFETY: frees view buffer.
            unsafe { pfree(owned.cast::<c_void>()) };
        }
        return Err(st);
    }
    if b.cache[victim].cap < raw as usize {
        // SAFETY: grows victim buffer in `b.cx`.
        b.cache[victim].raw =
            unsafe { regrow_in(b.cx, b.cache[victim].raw.cast::<c_void>(), raw as usize) };
        b.cache[victim].cap = raw as usize;
    }
    // SAFETY: `packed` spans `stored` bytes and `victim.raw` spans `raw` bytes.
    let src = unsafe { slice::from_raw_parts(packed.cast::<u8>(), stored as usize) };
    // SAFETY: `victim.raw` has capacity `raw`.
    let dst = unsafe { slice::from_raw_parts_mut(b.cache[victim].raw, raw as usize) };
    let ok = lz4_decompress_exact(src, dst);
    if !owned.is_null() {
        // SAFETY: frees view buffer.
        unsafe { pfree(owned.cast::<c_void>()) };
    }
    if !ok {
        return Err(set_err(
            err,
            SiftStatus::ErrCorruptOtherData,
            "invalid compressed scope ring block",
        ));
    }
    b.cache[victim].block = i;
    b.clock += 1;
    b.cache[victim].used = b.clock;
    Ok(b.cache[victim].raw)
}

unsafe fn topk_load_fences(b: &mut TopKBlocks, err: *mut SiftErrBuf) -> Result<bool, SiftStatus> {
    let n = b.count;
    let entry_sz = if b.wide {
        size_of::<SiftScopeTopKBlock64C>()
    } else {
        size_of::<SiftScopeTopKBlockC>()
    };
    let bytes = ((n as usize) + 1) * entry_sz;
    if n < 2 || b.disk.len < bytes as u64 {
        return Ok(false);
    }
    let dir = b.disk.len - bytes as u64;
    // SAFETY: allocates fence table in `b.cx`.
    b.fences = unsafe {
        palloc_in(
            b.cx,
            ((n as usize) + 1) * size_of::<SiftScopeTopKBlock64C>(),
            false,
        )
    }
    .cast::<SiftScopeTopKBlock64C>();
    if b.wide {
        // SAFETY: reads 64-bit fences.
        let st = unsafe {
            sift_f2a_bytes_read(
                ptr::from_ref(&b.disk).cast::<c_void>(),
                dir,
                bytes as u64,
                b.fences.cast::<c_void>(),
                err,
            )
        };
        if !st.is_ok() {
            return Err(st);
        }
    } else {
        let mut small = vec![SiftScopeTopKBlockC::default(); n as usize + 1];
        // SAFETY: reads 32-bit fences.
        let st = unsafe {
            sift_f2a_bytes_read(
                ptr::from_ref(&b.disk).cast::<c_void>(),
                dir,
                bytes as u64,
                small.as_mut_ptr().cast::<c_void>(),
                err,
            )
        };
        if !st.is_ok() {
            return Err(st);
        }
        for (i, sm) in small.iter().enumerate() {
            // SAFETY: `i <= n`.
            unsafe {
                *b.fences.add(i) = SiftScopeTopKBlock64C {
                    raw_off: u64::from(sm.raw_off),
                    stored_off: u64::from(sm.stored_off),
                };
            }
        }
    }
    // SAFETY: `b.fences` has `n + 1` elements.
    let (f0, fn_) = unsafe { (*b.fences, *b.fences.add(n as usize)) };
    if f0.raw_off != 0 || f0.stored_off != 0 || fn_.stored_off != dir {
        return Ok(false);
    }
    for i in 0..n {
        // SAFETY: `i + 1 <= n`.
        let (a, z) = unsafe { (*b.fences.add(i as usize), *b.fences.add(i as usize + 1)) };
        if z.raw_off < a.raw_off || z.stored_off < a.stored_off {
            return Ok(false);
        }
        let raw = z.raw_off - a.raw_off;
        let stored = z.stored_off - a.stored_off;
        if raw > u64::from(b.cap) || stored > raw || raw > stored.saturating_mul(255) {
            return Ok(false);
        }
        if stored < raw {
            let st = require_lz4(err);
            if !st.is_ok() {
                return Err(st);
            }
        }
    }
    b.loaded = true;
    Ok(true)
}
