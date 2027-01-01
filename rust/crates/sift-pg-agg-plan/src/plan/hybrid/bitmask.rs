use crate::hooks;
use crate::plan::common::StoredHandle;
use crate::plan::s1::hybrid::exec;
use core::ffi::{c_int, c_void};
use core::sync::atomic::{AtomicU64, Ordering};
pub use sift_abi::ffi::CItemPointerData;
use sift_host::SiftError;
use sift_pg_base::pg::borrow::PgRefOpt;
pub use sift_pg_bm25::eval_abi::CSiftPageMatch;
pub use sift_plan_ir::hybrid_bitmask_wire_types::{CHybridParTotals, CHybridRow};
use sift_planner::hybrid_scan::{
    HybridStringVerdict, SIFT_LIKE_EQUAL, SIFT_OFFMASK_WORDS, hybrid_array_output_type, hybrid_ascii_lower,
    hybrid_classify_string_lit, hybrid_has_non_ascii, hybrid_has_upper_or_high, hybrid_match_page_next,
    hybrid_table_output_type, hybrid_type_usable,
};
use sift_shred::like_needle::{LikeShape, parse_like_shape};

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftMatchKeys {
    pub it: Option<core::ptr::NonNull<sift_abi::handles::SiftMatchIter>>,
    pub pm: CSiftPageMatch,
    pub word: c_int,
}
sift_pg_base::from_zeros!(CSiftMatchKeys);

#[repr(C)]
#[derive(Debug)]
pub struct CHybridParHdr {
    pub magic: u32,
    pub n_units: u32,
    pub blk_step: u32,
    pub nblocks: u32,
    pub agg_off: usize,
    pub dir_dp: u64,
    pub chunks: AtomicU64,
    pub bridge_tids: AtomicU64,
    pub grans_seen: AtomicU64,
    pub grans_skipped: AtomicU64,
    pub rows_agg: AtomicU64,
    pub heap_vet_rows: AtomicU64,
    pub workers_ran: AtomicU64,
}

#[inline]
pub const fn sift_hybrid_tid_of_core(key: u64) -> CItemPointerData {
    let blk = (key >> 16) as u32;
    let off = (key & 0xFFFF) as u16;
    CItemPointerData { bi_hi: (blk >> 16) as u16, bi_lo: (blk & 0xFFFF) as u16, ip_posid: off }
}

#[inline]
pub fn sift_hybrid_key_of_tid(tid: CItemPointerData) -> u64 {
    (u64::from(tid.bi_hi) << 32) | (u64::from(tid.bi_lo) << 16) | u64::from(tid.ip_posid)
}

pub unsafe extern "C" fn sift_match_page_next(pm: *mut CSiftPageMatch, word: *mut c_int, key: *mut u64) -> bool {
    // SAFETY: C callers pass valid mutable pointers for `pm`, `word`, and `key`.
    unsafe {
        let (pm_ref, w_ref) = (&mut *pm, &mut *word);
        if let Some(k) = hybrid_match_page_next(&mut pm_ref.offmask, pm_ref.blk, w_ref) {
            *key = k;
            true
        } else {
            false
        }
    }
}

pub fn match_pages_next_impl(mk: &mut CSiftMatchKeys) -> Result<Option<(u32, [u64; SIFT_OFFMASK_WORDS])>, SiftError> {
    let it = mk.it.map_or(0, |it| it.as_ptr() as usize as u64);
    let pm_u = (&raw mut mk.pm).cast::<c_void>() as usize as u64;
    if exec::iter_next(it, pm_u)? == 0 {
        return Ok(None);
    }
    Ok(Some((mk.pm.blk, mk.pm.offmask)))
}

pub fn match_keys_next_impl(mk: &mut CSiftMatchKeys) -> Result<Option<(u64, f32)>, SiftError> {
    loop {
        if let Some(k) = hybrid_match_page_next(&mut mk.pm.offmask, mk.pm.blk, &mut mk.word) {
            return Ok(Some((k, 0.0)));
        }
        if match_pages_next_impl(mk)?.is_none() {
            return Ok(None);
        }
        mk.word = 0;
    }
}

pub fn hybrid_usable_output_core(is_table: bool, typid: u32, col_flags: u32, bad_flags: u32) -> bool {
    if is_table {
        return hybrid_table_output_type(typid);
    }
    if (col_flags & bad_flags) != 0 {
        return false;
    }
    hybrid_type_usable(typid) || hybrid_array_output_type(typid)
}

pub unsafe fn hybrid_visible_batch_impl(
    vis: Option<core::ptr::NonNull<sift_abi::handles::SiftVis>>,
    tids: &[u64],
    batch: &super::state::CSiftHybridBatch,
    live: &mut [u64],
) -> Result<(), SiftError> {
    let n_u = tids.len();
    if n_u == 0 {
        return Ok(());
    }
    let mut blocks: Vec<u32> = Vec::with_capacity(n_u);
    let mut rows: Vec<usize> = Vec::with_capacity(n_u);
    for (i, &t) in tids.iter().enumerate() {
        if ((live[i >> 6] >> (i & 63)) & 1) != 0 {
            rows.push(i);
            blocks.push((t >> 16) as u32);
        }
    }
    let m = rows.len();
    if m == 0 {
        return Ok(());
    }
    let vis = unsafe { vis.borrow() }.as_ptr().cast::<sift_abi::PgNode>();
    let mut allvis = vec![0u64; m.div_ceil(64) + 1];
    // SAFETY: the visibility handle lives through this batch.
    unsafe { hooks::vis_blocks_allvisible(vis.cast(), &blocks, &mut allvis) }?;
    // SAFETY: the trust callback and its argument live through this batch.
    if let Some(trust) = batch.vm_trusted
        && !unsafe { sift_pg_base::pg::pg_try_call(|| trust(batch.vm_arg)) }?
    {
        allvis.fill(0);
    }
    let mut dirty: Vec<(u32, usize)> = Vec::new();
    for j in 0..m {
        if ((allvis[j >> 6] >> (j & 63)) & 1) == 0 {
            dirty.push((blocks[j], rows[j]));
        }
    }
    if dirty.is_empty() {
        return Ok(());
    }
    dirty.sort_unstable();
    let max_off = (SIFT_OFFMASK_WORDS * 64) as u32;
    for group in dirty.chunk_by(|a, b| a.0 == b.0) {
        let blk = group[0].0;
        let mut offmask = [0u64; SIFT_OFFMASK_WORDS];
        for &(_, r) in group {
            let off = (tids[r] & 0xFFFF) as u32;
            if off > 0 && off <= max_off {
                let idx = (off - 1) as usize;
                offmask[idx >> 6] |= 1u64 << (idx & 63);
            }
        }
        unsafe { hooks::vis_filter_page(vis.cast(), blk, &mut offmask) }?;
        for &(_, r) in group {
            let off = (tids[r] & 0xFFFF) as u32;
            let keep = if off > 0 && off <= max_off {
                let idx = (off - 1) as usize;
                ((offmask[idx >> 6] >> (idx & 63)) & 1) != 0
            } else {
                false
            };
            if !keep {
                live[r >> 6] &= !(1u64 << (r & 63));
            }
        }
    }
    Ok(())
}

pub fn hybrid_par_hdr_init_core(hdr: &CHybridParHdr) {
    let h = hdr;
    h.chunks.store(0, Ordering::Relaxed);
    h.bridge_tids.store(0, Ordering::Relaxed);
    h.grans_seen.store(0, Ordering::Relaxed);
    h.grans_skipped.store(0, Ordering::Relaxed);
    h.rows_agg.store(0, Ordering::Relaxed);
    h.heap_vet_rows.store(0, Ordering::Relaxed);
    h.workers_ran.store(0, Ordering::Relaxed);
}

pub fn hybrid_par_hdr_publish_core(
    hdr: &CHybridParHdr,
    chunks: u64,
    bridge_tids: u64,
    grans_seen: u64,
    grans_skipped: u64,
    rows_agg: u64,
    heap_vet_rows: u64,
    is_worker: bool,
) {
    let h = hdr;
    h.chunks.fetch_add(chunks, Ordering::Relaxed);
    h.bridge_tids.fetch_add(bridge_tids, Ordering::Relaxed);
    h.grans_seen.fetch_add(grans_seen, Ordering::Relaxed);
    h.grans_skipped.fetch_add(grans_skipped, Ordering::Relaxed);
    h.rows_agg.fetch_add(rows_agg, Ordering::Relaxed);
    h.heap_vet_rows.fetch_add(heap_vet_rows, Ordering::Relaxed);
    if is_worker {
        h.workers_ran.fetch_add(1, Ordering::Relaxed);
    }
}

pub fn hybrid_par_hdr_totals_core(h: &CHybridParHdr, out: &mut CHybridParTotals) {
    let totals = CHybridParTotals {
        chunks: h.chunks.load(Ordering::Relaxed),
        bridge_tids: h.bridge_tids.load(Ordering::Relaxed),
        grans_seen: h.grans_seen.load(Ordering::Relaxed),
        grans_skipped: h.grans_skipped.load(Ordering::Relaxed),
        rows_agg: h.rows_agg.load(Ordering::Relaxed),
        heap_vet_rows: h.heap_vet_rows.load(Ordering::Relaxed),
        workers_ran: h.workers_ran.load(Ordering::Relaxed),
    };
    *out = totals;
}

pub fn hybrid_eval_string_core(is_ieq: bool, fold: bool, src: &[u8], dst: &mut [u8]) -> (u32, HybridStringVerdict) {
    if fold {
        hybrid_ascii_lower(src, dst);
    } else if !src.is_empty() {
        dst.copy_from_slice(src);
    }
    let (shape, litlen) = if !is_ieq {
        let (s, best) = parse_like_shape(dst, Some(b'\\'));
        let len = best.len().min(dst.len());
        if len > 0 {
            dst[..len].copy_from_slice(&best[..len]);
        }
        let code = match s {
            LikeShape::Other => 0,
            LikeShape::Contains => 1,
            LikeShape::Prefix => 2,
            LikeShape::Suffix => 3,
            LikeShape::Equal => 4,
        };
        (code, len as u32)
    } else {
        (SIFT_LIKE_EQUAL, src.len() as u32)
    };
    let verdict = hybrid_classify_string_lit(is_ieq, fold, shape, &dst[..litlen as usize]);
    (litlen, verdict)
}

pub fn hybrid_iin_elem_class_core(bytes: &[u8]) -> c_int {
    if hybrid_has_non_ascii(bytes) {
        1
    } else if hybrid_has_upper_or_high(bytes) {
        2
    } else {
        0
    }
}
