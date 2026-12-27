//! Live Rust replacement for `src/col/f2/cube/ring_io.c`.
//!
//! Block-compressed `SEC_SCOPE_TOPK` ring section writer, block reader with
//! 8-slot LRU cache, lazy fence loader, and block-append refresher.

use core::ffi::{c_char, c_void};
use core::mem::size_of;
use core::{ptr, slice};

use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};

use crate::c_host::sift_host_colz_available;
use crate::f2::cube::abi::{
    SIFT_L2_HAS_TOPK, SIFT_SCOPE_KEY_BLOCK, SIFT_SCOPE_TOPK_CAP, SIFT_SCOPE_TOPK_LZ4_MIN_PCT,
    SIFT_SEC_LZ4, SIFT_SEC_TOPK_BLOCKS, SIFT_SEC_TOPK_BLOCKS64, SiftKeyRecC, SiftScopeNewestC,
    SiftScopeSectionC, SiftScopeTopKBlock64C, SiftScopeTopKBlockC, SiftScopeTopKEntryWideC,
    SiftTopKHeapC, StringInfoDataC, sift_f2a_allocset_create, sift_f2a_bytes_read,
    sift_f2a_bytes_view, sift_f2a_mcxt_delete, sift_f2a_meta_topk_get, sift_f2a_meta_topk_set,
    sift_f2a_ring_count, sift_f2a_ring_offset, sift_f2a_ring_start, sift_f2a_rings_bytes,
    sift_f2a_scope_stream_range, sift_f2a_scope_topk_get_ring, sift_f2a_scope_write,
    sift_f2a_topk_read, sift_f2a_topk_read_blocks_fn, sift_f2a_write_len,
};
use crate::f2::cube::heap::sift_rs_f2a_topk_write;
use crate::f2::cube::wire::{
    SIFT_CC_ALG_LZ4, lz4_decompress_exact, lz4_try_compress, require_lz4, scope_inner_lz4,
};
use crate::f2::cube::{palloc, palloc_in, pfree, regrow_in, set_err};
use crate::host::sift_host_current_mcxt;

pub(crate) mod blocks;

pub use blocks::{
    sift_rs_f2a_scope_topk_append_blocks, sift_rs_f2a_scope_topk_can_append,
    sift_rs_f2a_scope_topk_open_blocks,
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
pub(crate) struct TopKBlocks {
    disk: SiftScopeSectionC,
    cx: *mut HostMemCtx,
    parent_cx: *mut HostMemCtx,
    meta: *mut crate::cube::abi::SiftScopeMetaC,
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
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let si_data = palloc(1024, false).cast::<c_char>();
        let mut si = StringInfoDataC {
            data: si_data,
            len: 0,
            maxlen: 1024,
            cursor: 0,
        };
        *si_data = 0;
        for r in 0..nrings {
            let mut e = [SiftScopeNewestC::default(); SIFT_SCOPE_TOPK_CAP];
            let mut n = sift_f2a_ring_count(&rec.root, r);
            if !rec.from.is_null() {
                let st = sift_f2a_scope_topk_get_ring(
                    rec.from,
                    &rec.root,
                    r,
                    e.as_mut_ptr(),
                    &mut n,
                    err,
                );
                if !st.is_ok() {
                    pfree(si.data);
                    return st;
                }
            } else {
                let start = sift_f2a_ring_start(&rec.root, r, rec.topk_wide);
                let st = sift_f2a_topk_read(
                    rec.topk.add(start as usize),
                    n,
                    rec.topk_wide,
                    e.as_mut_ptr(),
                    err,
                );
                if !st.is_ok() {
                    pfree(si.data);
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
            let st = sift_rs_f2a_topk_write(
                &h,
                wide,
                ptr::from_mut(&mut si).cast::<c_void>(),
                &mut wn,
                err,
            );
            if !st.is_ok() {
                pfree(si.data);
                return st;
            }
            if si.len > 0 {
                out.extend_from_slice(slice::from_raw_parts(si.data.cast::<u8>(), si.len as usize));
            }
        }
        pfree(si.data);
        SiftStatus::Ok
    }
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
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        for rec in recs.iter_mut() {
            if (rec.root.flags & SIFT_L2_HAS_TOPK) == 0 {
                continue;
            }
            let bytes = sift_f2a_rings_bytes(&rec.root, nrings, wide);
            let off = raw_off + out.len() as u64;
            if rec.topk_wide != wide {
                crate::try_status!(put_ring_as(out, rec, wide, nrings, err));
            } else if !rec.from.is_null() {
                let blocks::MetaTopkGet {
                    topk: from_topk, ..
                } = blocks::meta_topk_get(rec.from);
                let roff = sift_f2a_ring_offset(&rec.root);
                let old_len = out.len();
                out.resize(old_len + bytes as usize, 0);
                if bytes > 0 {
                    crate::try_status!(sift_f2a_bytes_read(
                        ptr::from_ref(&from_topk),
                        roff,
                        u64::from(bytes),
                        out.as_mut_ptr().add(old_len).cast::<c_void>(),
                        err,
                    ));
                }
            } else if bytes > 0 {
                out.extend_from_slice(slice::from_raw_parts(rec.topk.cast::<u8>(), bytes as usize));
            }
            rec.root.topk_off = off as u32;
            rec.root.reserved0 = (off >> 32) as u32;
        }
        SiftStatus::Ok
    }
}

/// FFI entrypoint for `sift_scope_topk_write`.
///
/// # Safety
/// `out`, `recs`, and `flags_out` must be valid.
pub unsafe fn sift_rs_f2a_scope_topk_write(
    out: *mut crate::cube::abi::SiftScopeWriteC,
    recs: *mut SiftKeyRecC,
    nrecs: u32,
    nrings: u32,
    wide: bool,
    flags_out: &mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let n = nrecs.div_ceil(SIFT_SCOPE_KEY_BLOCK);
        let start = sift_f2a_write_len(out);
        let rec_sl = if nrecs == 0 {
            &mut [][..]
        } else {
            slice::from_raw_parts_mut(recs, nrecs as usize)
        };
        let mut block = Vec::new();
        if n <= 1 {
            crate::try_status!(write_block_vec(&mut block, 0, rec_sl, nrings, wide, err));
            let lz4 = match pack_block_vec(&mut block, true, err) {
                Ok(v) => v,
                Err(st) => return st,
            };
            let st = crate::f2::cube::write_bytes_st(out, &block, err);
            if st.is_ok() {
                *flags_out = if lz4 { SIFT_SEC_LZ4 } else { 0 };
            }
            return st;
        }
        let mut dir = vec![SiftScopeTopKBlock64C::default(); n as usize + 1];
        let mut raw = 0u64;
        for i in 0..n {
            let first = (i * SIFT_SCOPE_KEY_BLOCK) as usize;
            let cnt = (nrecs as usize - first).min(SIFT_SCOPE_KEY_BLOCK as usize);
            let stored_off = sift_f2a_write_len(out) - start;
            dir[i as usize] = SiftScopeTopKBlock64C {
                raw_off: raw,
                stored_off,
            };
            block.clear();
            crate::try_status!(write_block_vec(
                &mut block,
                raw,
                &mut rec_sl[first..first + cnt],
                nrings,
                wide,
                err,
            ));
            raw += block.len() as u64;
            if let Err(st) = pack_block_vec(&mut block, false, err) {
                return st;
            }
            crate::try_status!(crate::f2::cube::write_bytes_st(out, &block, err));
        }
        let end_stored = sift_f2a_write_len(out) - start;
        dir[n as usize] = SiftScopeTopKBlock64C {
            raw_off: raw,
            stored_off: end_stored,
        };
        let mut flags = 0u32;
        crate::try_status!(blocks::write_topk_fences_dir(out, &dir, &mut flags, err));
        *flags_out = flags;
        SiftStatus::Ok
    }
}

unsafe fn unpack_block(
    b: &mut TopKBlocks,
    i: u32,
    stored: u32,
    raw: u32,
    err: *mut SiftErrBuf,
) -> Result<*mut u8, SiftStatus> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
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
        let mut owned = ptr::null_mut();
        let mut packed = ptr::null();
        let stored_off = (*b.fences.add(i as usize)).stored_off;
        crate::check_status(sift_f2a_bytes_view(
            ptr::from_ref(&b.disk),
            stored_off,
            u64::from(stored),
            &mut owned,
            &mut packed,
            err,
        ))?;
        let st = require_lz4(err);
        if !st.is_ok() {
            if !owned.is_null() {
                pfree(owned);
            }
            return Err(st);
        }
        if b.cache[victim].cap < raw as usize {
            b.cache[victim].raw =
                regrow_in(b.cx, b.cache[victim].raw.cast::<c_void>(), raw as usize);
            b.cache[victim].cap = raw as usize;
        }
        let (src, dst) = (
            slice::from_raw_parts(packed.cast::<u8>(), stored as usize),
            slice::from_raw_parts_mut(b.cache[victim].raw, raw as usize),
        );
        let ok = lz4_decompress_exact(src, dst);
        if !owned.is_null() {
            pfree(owned);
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
}

unsafe fn topk_load_fences(b: &mut TopKBlocks, err: *mut SiftErrBuf) -> Result<bool, SiftStatus> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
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
        b.fences = palloc_in(
            b.cx,
            ((n as usize) + 1) * size_of::<SiftScopeTopKBlock64C>(),
            false,
        )
        .cast::<SiftScopeTopKBlock64C>();
        if b.wide {
            crate::check_status(sift_f2a_bytes_read(
                ptr::from_ref(&b.disk),
                dir,
                bytes as u64,
                b.fences.cast::<c_void>(),
                err,
            ))?;
        } else {
            let mut small = vec![SiftScopeTopKBlockC::default(); n as usize + 1];
            crate::check_status(sift_f2a_bytes_read(
                ptr::from_ref(&b.disk),
                dir,
                bytes as u64,
                small.as_mut_ptr().cast::<c_void>(),
                err,
            ))?;
            for (i, sm) in small.iter().enumerate() {
                *b.fences.add(i) = SiftScopeTopKBlock64C {
                    raw_off: u64::from(sm.raw_off),
                    stored_off: u64::from(sm.stored_off),
                };
            }
        }
        let (f0, fn_) = (*b.fences, *b.fences.add(n as usize));
        if f0.raw_off != 0 || f0.stored_off != 0 || fn_.stored_off != dir {
            return Ok(false);
        }
        for i in 0..n {
            let (a, z) = (*b.fences.add(i as usize), *b.fences.add(i as usize + 1));
            if z.raw_off < a.raw_off || z.stored_off < a.stored_off {
                return Ok(false);
            }
            let raw = z.raw_off - a.raw_off;
            let stored = z.stored_off - a.stored_off;
            if raw > u64::from(b.cap) || stored > raw || raw > stored.saturating_mul(255) {
                return Ok(false);
            }
            if stored < raw {
                crate::check_status(require_lz4(err))?;
            }
        }
        b.loaded = true;
        Ok(true)
    }
}
