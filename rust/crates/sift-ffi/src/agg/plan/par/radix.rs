//! Live C-ABI exports for `src/agg/par/{radix,dist}.c`.
//!
//! Pure Rust radix sizing, atomic chunk/partition cursors, distinct record header framing,
//! and lean-distinct spec predicates. Zero `siglongjmp` unwinds cross Rust frames.

use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use core::sync::atomic::{AtomicU32, AtomicU64, Ordering};

use crate::agg1_exec_ffi::{
    CALL_OFF_ARG, CALL_OFF_KIND, CALL_OFF_NXCOLS, COL_OFF_SCALE, COL_OFF_TYPID,
    SAGG_COUNT_DISTINCT, SIFT_AGG_CALL_SIZE, SIFT_AGG_SCALE_DATUM, SPEC_OFF_AGG, SPEC_OFF_NAGGS,
    SPEC_OFF_NSETS,
};

const SIFT_RADIX_CHUNK_SIZE: usize = 64 * 1024;
const SIFT_RADIX_NO_CHUNK: u32 = u32::MAX;
const SIFT_RADIX_DSM_POOL_MAX_BYTES: u64 = 64 << 20;
const SIFT_RADIX_MQ_SIZE: usize = 64 * 1024;
const SIFT_RADIX_MQ_WIDE_WORKERS: c_int = 8;
const SIFT_RADIX_MQ_WIDE_SIZE: usize = 256 * 1024;
const SIFT_RADIX_CHUNK_BATCH: u32 = 4;
const SIFT_RADIX_BATCH_POOL: u32 = 32;
const SIFT_RADIX_STAGE: u64 = 8192;
const SIFT_RADIX_STAGE_MIN: u64 = 512;

const PLEN_BIG: u32 = u16::MAX as u32;
const AGGREC_DIST_FUSED: u16 = 0x0020;

/// C-ABI mirror of `SiftAggDistRec` (`src/agg/par/par.h`, size 32).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftAggDistRec {
    pub len: u32,
    pub plen: u16,
    pub flags: u16,
    pub hash64: u64,
    pub value: i64,
    pub slot: u16,
    pub pad: u16,
    pub _pad2: u32,
}

const _: () = assert!(size_of::<CSiftAggDistRec>() == 32);

#[inline]
const fn align_up(v: usize, a: usize) -> usize {
    (v + a - 1) & !(a - 1)
}

#[inline]
const fn mq_size_for(n_workers: c_int) -> usize {
    if n_workers >= SIFT_RADIX_MQ_WIDE_WORKERS {
        SIFT_RADIX_MQ_WIDE_SIZE
    } else {
        SIFT_RADIX_MQ_SIZE
    }
}

/// Computes `SiftParCoord` custom DSM size (`sift_rs_par_coord_size_custom`).
pub(crate) fn sift_rs_par_coord_size_custom(
    coord_sizeof: usize,
    morsel1_sizeof: usize,
    shm_align: usize,
    max_chunks: u32,
) -> usize {
    let hdr = align_up(coord_sizeof, shm_align);
    let mspan = align_up(morsel1_sizeof, shm_align);
    shm_align + hdr + mspan + SIFT_RADIX_CHUNK_SIZE * (max_chunks as usize)
}

/// Computes `SiftParCoord` full DSM size (`sift_rs_par_coord_size`).
pub(crate) fn sift_rs_par_coord_size(
    coord_sizeof: usize,
    morsel1_sizeof: usize,
    shm_align: usize,
    max_chunks: u32,
    n_workers: c_int,
) -> usize {
    sift_rs_par_coord_size_custom(coord_sizeof, morsel1_sizeof, shm_align, max_chunks)
        + mq_size_for(n_workers) * (n_workers as usize)
}

/// Computes worker MQ size (`sift_rs_par_mq_size_for`).
pub(crate) fn sift_rs_par_mq_size_for(n_workers: c_int) -> usize {
    mq_size_for(n_workers)
}

/// Computes chunk pool budget (`sift_rs_par_budget_chunks`).
pub(crate) fn sift_rs_par_budget_chunks(hash_mem_limit: u64) -> u32 {
    let budget = (hash_mem_limit / 2).min(SIFT_RADIX_DSM_POOL_MAX_BYTES);
    (budget / SIFT_RADIX_CHUNK_SIZE as u64).max(1) as u32
}

/// Computes per-partition staging capacity (`sift_rs_par_stage_cap`).
pub(crate) fn sift_rs_par_stage_cap(hash_mem_limit: u64, n_participants: u32, n_parts: u32) -> u32 {
    let per = hash_mem_limit / u64::from(n_participants) / 4 / u64::from(n_parts);
    per.clamp(SIFT_RADIX_STAGE_MIN, SIFT_RADIX_STAGE) as u32
}

/// Atomically claims the next chunk index from `next_free_chunk` with local batching.
///
/// # Safety
/// `next_free_chunk`, `pool_next`, and `pool_end` must be valid pointers.
pub(crate) unsafe fn sift_rs_radix_take_chunk(
    next_free_chunk: *const AtomicU32,
    max_chunks: u32,
    n_participants: u32,
    pool_next: *mut u32,
    pool_end: *mut u32,
) -> u32 {
    // SAFETY: pointers are valid.
    let (pn, pe) = unsafe { (&mut *pool_next, &mut *pool_end) };
    if *pn >= max_chunks {
        return SIFT_RADIX_NO_CHUNK;
    }
    if *pn == *pe {
        let batch = if max_chunks >= SIFT_RADIX_BATCH_POOL * n_participants {
            SIFT_RADIX_CHUNK_BATCH
        } else {
            1
        };
        // SAFETY: `next_free_chunk` is a valid shared atomic u32.
        let got = unsafe { (*next_free_chunk).fetch_add(batch, Ordering::SeqCst) };
        *pn = got;
        *pe = got.saturating_add(batch);
    }
    if *pn < max_chunks {
        let idx = *pn;
        *pn += 1;
        idx
    } else {
        SIFT_RADIX_NO_CHUNK
    }
}

/// Fast-path atomic CAS reservation on `part->head` (`sift_rs_radix_reserve_fast`).
/// Returns `true` if space was reserved in the current chunk without rollover.
///
/// # Safety
/// `head_atomic`, `chunk_out`, `at_out`, and `cur_out` must be valid pointers.
pub(crate) unsafe fn sift_rs_radix_reserve_fast(
    head_atomic: *const AtomicU64,
    len: u32,
    payload_max: u32,
    chunk_out: *mut u32,
    at_out: *mut u32,
    cur_out: *mut u32,
) -> bool {
    // SAFETY: `head_atomic` is a valid shared atomic u64.
    let ha = unsafe { &*head_atomic };
    let mut head = ha.load(Ordering::Acquire);
    loop {
        let cur = (head >> 32) as u32;
        let used = head as u32;
        if cur != SIFT_RADIX_NO_CHUNK && used.saturating_add(len) <= payload_max {
            let next = (u64::from(cur) << 32) | u64::from(used + len);
            match ha.compare_exchange_weak(head, next, Ordering::SeqCst, Ordering::Acquire) {
                Ok(_) => {
                    // SAFETY: output pointers are valid.
                    unsafe {
                        *chunk_out = cur;
                        *at_out = used;
                    }
                    return true;
                }
                Err(actual) => {
                    head = actual;
                    continue;
                }
            }
        }
        // SAFETY: `cur_out` is valid.
        unsafe { *cur_out = cur };
        return false;
    }
}

/// Computes `value_head(flags, plen)` for `agg/par/dist.c` (`sift_rs_dist_value_head`).
pub(crate) fn sift_rs_dist_value_head(flags: u16, plen: u32) -> u32 {
    size_of::<CSiftAggDistRec>() as u32
        + if plen >= PLEN_BIG { 4 } else { 0 }
        + if (flags & AGGREC_DIST_FUSED) != 0 {
            8
        } else {
            0
        }
}

/// Writes a `SiftAggDistRec` header + optional extended length/mask + prefix + zero padding.
///
/// # Safety
/// `rec` must have `rlen` writable bytes; if `plen > 0`, `prefix` must have `plen` readable bytes.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_rs_dist_fill_value(
    rec: *mut u8,
    rlen: u32,
    flags: u16,
    slot: u32,
    hash: u64,
    value: u64,
    mask: u64,
    prefix: *const u8,
    plen: u32,
) {
    let h = CSiftAggDistRec {
        len: rlen,
        plen: plen.min(PLEN_BIG) as u16,
        flags,
        hash64: hash,
        value: value as i64,
        slot: slot as u16,
        pad: 0,
        _pad2: 0,
    };
    let mut at = size_of::<CSiftAggDistRec>();
    // SAFETY: `rec` has at least `rlen >= at` bytes.
    unsafe { ptr::copy_nonoverlapping((&h as *const CSiftAggDistRec).cast::<u8>(), rec, at) };
    if plen >= PLEN_BIG {
        // SAFETY: `at + 4 <= rlen`.
        unsafe { ptr::copy_nonoverlapping(plen.to_ne_bytes().as_ptr(), rec.add(at), 4) };
        at += 4;
    }
    if (flags & AGGREC_DIST_FUSED) != 0 {
        // SAFETY: `at + 8 <= rlen`.
        unsafe { ptr::copy_nonoverlapping(mask.to_ne_bytes().as_ptr(), rec.add(at), 8) };
        at += 8;
    }
    if plen > 0 && !prefix.is_null() {
        // SAFETY: `prefix` has `plen` bytes and `at + plen <= rlen`.
        unsafe { ptr::copy_nonoverlapping(prefix, rec.add(at), plen as usize) };
    }
    let pad = (rlen as usize).saturating_sub(at + plen as usize);
    if pad > 0 {
        // SAFETY: tail padding fits inside `rlen`.
        unsafe { ptr::write_bytes(rec.add(at + plen as usize), 0, pad) };
    }
}

/// Checks whether the non-key portion of `spec` qualifies for lean flat-u64 distinct (`sift_rs_par_dist_lean_aggs`).
///
/// # Safety
/// `spec` must be a valid `SiftAggSpec` pointer.
pub(crate) unsafe fn sift_rs_par_dist_lean_aggs(spec: *const c_void) -> bool {
    use sift_abi::agg::SAGG_AVG_DISTINCT;
    use sift_abi::agg::SAGG_SUM_DISTINCT;
    let base = spec.cast::<u8>();
    // SAFETY: offsets match `SiftAggSpec`.
    let (naggs, agg_ptr, nsets) = unsafe {
        (
            *base.add(SPEC_OFF_NAGGS).cast::<i32>(),
            *base.add(SPEC_OFF_AGG).cast::<*const u8>(),
            *base.add(SPEC_OFF_NSETS).cast::<i32>(),
        )
    };
    if nsets != 0 || agg_ptr.is_null() || naggs <= 0 {
        return false;
    }
    let mut any = false;
    for j in 0..naggs as usize {
        // SAFETY: `agg_ptr` has `naggs` `SiftAggCall` elements.
        let call = unsafe { agg_ptr.add(j * SIFT_AGG_CALL_SIZE) };
        // SAFETY: offsets match `SiftAggCall`.
        let (kind, nxcols, typid, scale) = unsafe {
            (
                *call.add(CALL_OFF_KIND).cast::<u32>(),
                *call.add(CALL_OFF_NXCOLS).cast::<i32>(),
                *call.add(CALL_OFF_ARG + COL_OFF_TYPID).cast::<u32>(),
                *call.add(CALL_OFF_ARG + COL_OFF_SCALE).cast::<i32>(),
            )
        };
        let is_dist = matches!(
            kind,
            SAGG_COUNT_DISTINCT | SAGG_SUM_DISTINCT | SAGG_AVG_DISTINCT
        );
        if is_dist {
            if kind != SAGG_COUNT_DISTINCT || nxcols != 0 || scale == SIFT_AGG_SCALE_DATUM {
                return false;
            }
            // `sift_agg_col_class` is I32/I64/BOOL for int2/int4/int8/date/ts/tstz/numeric(scaled)/bool
            let flat_oid = matches!(typid, 16 | 20 | 21 | 23 | 1082 | 1114 | 1184 | 1700);
            if !flat_oid {
                return false;
            }
            any = true;
        }
    }
    any
}
