use crate::plan::consts::SIFT_RADIX_DSM_POOL_MAX_BYTES_WORD as SIFT_RADIX_DSM_POOL_MAX_BYTES;
use core::ffi::c_int;
use core::mem::size_of;
use sift_abi::agg::SAGG_COUNT_DISTINCT;
use sift_pg_agg_abi::agg::CSiftAggSpec;
use sift_pg_agg_exec::abi::par::SIFT_RADIX_CHUNK_SIZE;
use sift_pg_agg_exec::common::agg_kind_distinct;
use sift_pg_agg_exec::consts::SIFT_AGG_SCALE_DATUM;
const SIFT_RADIX_MQ_SIZE: usize = 64 * 1024;
const SIFT_RADIX_MQ_WIDE_WORKERS: c_int = 8;
const SIFT_RADIX_MQ_WIDE_SIZE: usize = 256 * 1024;
const SIFT_RADIX_STAGE_WORD: u64 = sift_pg_base::abi::consts::SIFT_RADIX_STAGE as u64;
use sift_pg_base::abi::consts::SIFT_RADIX_STAGE_MIN;
const PLEN_BIG: u32 = u16::MAX as u32;
use sift_pg_agg_exec::abi::par::AGGREC_DIST_FUSED;
pub use sift_pg_agg_exec::abi::par::CSiftAggDistRec;
const _: () = assert!(size_of::<CSiftAggDistRec>() == 32);
#[inline]
const fn align_up(v: usize, a: usize) -> usize {
    (v + a - 1) & !(a - 1)
}
#[inline]
pub const fn sift_rs_par_mq_size_for(n_workers: c_int) -> usize {
    if n_workers >= SIFT_RADIX_MQ_WIDE_WORKERS { SIFT_RADIX_MQ_WIDE_SIZE } else { SIFT_RADIX_MQ_SIZE }
}
pub fn sift_rs_par_coord_size_custom(
    coord_sizeof: usize,
    morsel1_sizeof: usize,
    shm_align: usize,
    max_chunks: u32,
) -> usize {
    let hdr = align_up(coord_sizeof, shm_align);
    let mspan = align_up(morsel1_sizeof, shm_align);
    shm_align + hdr + mspan + SIFT_RADIX_CHUNK_SIZE * (max_chunks as usize)
}
pub fn sift_rs_par_coord_size(
    coord_sizeof: usize,
    morsel1_sizeof: usize,
    shm_align: usize,
    max_chunks: u32,
    n_workers: c_int,
) -> usize {
    sift_rs_par_coord_size_custom(coord_sizeof, morsel1_sizeof, shm_align, max_chunks)
        + sift_rs_par_mq_size_for(n_workers) * (n_workers as usize)
}
pub fn sift_rs_par_budget_chunks(hash_mem_limit: u64) -> u32 {
    let budget = (hash_mem_limit / 2).min(SIFT_RADIX_DSM_POOL_MAX_BYTES);
    (budget / SIFT_RADIX_CHUNK_SIZE as u64).max(1) as u32
}
pub fn sift_rs_par_stage_cap(hash_mem_limit: u64, n_participants: u32, n_parts: u32) -> u32 {
    let per = hash_mem_limit / u64::from(n_participants) / 4 / u64::from(n_parts);
    per.clamp(SIFT_RADIX_STAGE_MIN, SIFT_RADIX_STAGE_WORD) as u32
}
pub fn sift_rs_dist_value_head(flags: u16, plen: u32) -> u32 {
    size_of::<CSiftAggDistRec>() as u32
        + if plen >= PLEN_BIG { 4 } else { 0 }
        + if (flags & AGGREC_DIST_FUSED) != 0 { 8 } else { 0 }
}
#[derive(Debug)]
pub struct SiftRsDistFillValueArgs {
    pub rec: *mut u8,
    pub rlen: u32,
    pub flags: u16,
    pub slot: u32,
    pub hash: u64,
    pub value: u64,
    pub mask: u64,
    pub prefix: *const u8,
    pub plen: u32,
}
pub unsafe fn sift_rs_dist_fill_value(
    SiftRsDistFillValueArgs { rec, rlen, flags, slot, hash, value, mask, prefix, plen }: SiftRsDistFillValueArgs,
) {
    unsafe {
        let h = CSiftAggDistRec {
            len: rlen,
            plen: plen.min(PLEN_BIG) as u16,
            flags,
            hash64: hash,
            value: value as i64,
            slot: slot as u16,
            pad: 0,
            _tail: 0,
        };
        let mut at = size_of::<CSiftAggDistRec>();
        sift_pg_base::guard::copy_opt((&raw const h).cast::<u8>(), rec, at);
        if plen >= PLEN_BIG {
            sift_pg_base::guard::copy_opt(plen.to_ne_bytes().as_ptr(), rec.add(at), 4);
            at += 4;
        }
        if (flags & AGGREC_DIST_FUSED) != 0 {
            sift_pg_base::guard::copy_opt(mask.to_ne_bytes().as_ptr(), rec.add(at), 8);
            at += 8;
        }
        if plen > 0 && !prefix.is_null() {
            sift_pg_base::guard::copy_opt(prefix, rec.add(at), plen as usize);
        }
        let pad = (rlen as usize).saturating_sub(at + plen as usize);
        if pad > 0 {
            sift_pg_base::guard::opt_slice_mut(rec.add(at + plen as usize), pad).fill(0);
        }
    }
}
pub unsafe fn sift_rs_par_dist_lean_aggs(spec: *const sift_abi::PgNode) -> bool {
    let spec = unsafe { &*spec.cast::<CSiftAggSpec>() };
    if !spec.sets.is_empty() {
        return false;
    }
    let mut any = false;
    for call in spec.calls.iter().filter(|call| agg_kind_distinct(call.kind)) {
        if call.kind != SAGG_COUNT_DISTINCT
            || call.nxcols != 0
            || call.arg.scale == SIFT_AGG_SCALE_DATUM
            || !matches!(call.arg.typid, 16 | 20 | 21 | 23 | 1082 | 1114 | 1184 | 1700)
        {
            return false;
        }
        any = true;
    }
    any
}
