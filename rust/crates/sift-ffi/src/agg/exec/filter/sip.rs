//! Thin C-ABI shim for Sideways Information Passing (`src/agg/sip.h`),
//! backed by safe `sift_ht::sip` and `sift_ht::hash`.

#[cfg(feature = "host-pg")]
pub use crate::agg::exec::filter::sip_pg::*;

use core::sync::atomic::{AtomicBool, AtomicI64, AtomicU32, AtomicU64, Ordering};

use sift_abi::HostMemCtx;
use sift_agg_exec::{
    SIP_ADAPT_WARMUP_BATCHES, SIP_DISABLE_HIT_RATE, SIP_EXACT_MAX, SIP_REENABLE_HIT_RATE,
    SIP_REPROBE_GRANULES,
};
use sift_ht::hash::{hash_bytes, hash_lenpfx, hash1};
use sift_ht::sip::{
    SIP_FLAG_EMPTY, SIP_FLAG_HAS_BLOOM, SIP_FLAG_HAS_EXACT, SIP_FLAG_READY, exact_keys_insert,
    sbbf_insert_words, sbbf_measure_fpr, sbbf_probe_words, sip_adapt_finish_granule,
    sip_adapt_update_batch, sip_blocks_for, sip_budget_for_kb, sip_filter_bits, sip_finalize_flags,
    sip_mask_and_valid, sip_mask_popcount, sip_probe_granule_eval, sip_probe_hashes_mask,
    sip_probe_ints_mask,
};
use sift_sketches::sbbf::SBBF_BLOCK_BYTES;
use sift_vec::VEC_LEN;

use crate::c_host::sift_host_free;
use crate::guard::{opt_slice, opt_slice_mut};

use crate::agg::exec::abi::vec::{
    CSiftStrView, CSiftVec, SVEC_DATUM, SVEC_I32, SVEC_STRVIEW, host_alloc_in,
};

use crate::agg_core::consts::UUID_LEN;

/// C-ABI mirror of `SiftSipFilter` in `src/agg/sip.h`.
#[repr(C)]
#[derive(Debug)]
pub struct CSiftSipFilter {
    pub state_flags: AtomicU32,
    pub key_type: u32,
    pub n_exact: u16,
    pub exact_open: AtomicBool,
    pub hash_only: AtomicBool,
    pub min_key: AtomicI64,
    pub max_key: AtomicI64,
    pub exact_keys: [i64; SIP_EXACT_MAX],
    pub n_blocks: u32,
    pub n_inserted: AtomicU64,
}

const SIP_HDR_BYTES: usize =
    core::mem::size_of::<CSiftSipFilter>().next_multiple_of(SBBF_BLOCK_BYTES);

const _: () = {
    assert!(core::mem::size_of::<CSiftSipFilter>() == 560);
    assert!(SIP_HDR_BYTES == 576);
};

/// C-ABI mirror of `SiftSipStats` in `src/agg/sip.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftSipStats {
    pub granules_probed: u64,
    pub granules_pruned: u64,
    pub rows_in: u64,
    pub rows_out: u64,
}

/// C-ABI mirror of `SiftAdaptOp` in `src/core/adapt_pipe.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftAdaptOp {
    pub op_idx: u16,
    pub col: i16,
    pub stage: u32,
    pub barrier_group: u8,
    pub disabled: bool,
    pub seen: bool,
    pub ewma_pass: f64,
    pub ewma_cpu_ns: f64,
    pub ewma_io_bytes: f64,
    pub rank: f64,
    pub rows_in: u64,
    pub rows_out: u64,
    pub early_exits: u64,
}

const _: () = {
    assert!(core::mem::offset_of!(CSiftAdaptOp, disabled) == 9);
};

/// C-ABI mirror of `SiftSipProbeState` in `src/agg/sip.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftSipProbeState {
    pub stats: CSiftSipStats,
    pub ewma_hit_rate: f64,
    pub batches_probed: u32,
    pub granules_skipped_probe: u32,
    pub auto_disables: u32,
    pub auto_reenables: u32,
    pub reprobe_in: u32,
    pub reprobe_out: u32,
    pub vec_disabled: bool,
    pub reprobing: bool,
    pub op: *mut CSiftAdaptOp,
}

#[inline]
unsafe fn sip_blocks_slice<'a>(sip: *const CSiftSipFilter, n_blocks: u32) -> &'a [u32] {
    // SAFETY: `SiftSipFilter` is 32-byte aligned and stores `n_blocks * 8` `u32` words at `SIP_HDR_BYTES`.
    unsafe {
        let ptr = sip.cast::<u8>().add(SIP_HDR_BYTES).cast::<u32>();
        opt_slice(ptr, (n_blocks as usize) * 8)
    }
}

#[inline]
unsafe fn sip_blocks_slice_mut<'a>(sip: *mut CSiftSipFilter, n_blocks: u32) -> &'a mut [u32] {
    // SAFETY: caller holds exclusive build-side access to `sip` and its `n_blocks * 8` `u32` words.
    unsafe {
        let ptr = sip.cast::<u8>().add(SIP_HDR_BYTES).cast::<u32>();
        opt_slice_mut(ptr, (n_blocks as usize) * 8)
    }
}

/// Computes the SIP byte budget for a given `work_mem` in KiB (`sift_sip_budget_bytes`).
#[unsafe(no_mangle)]
pub extern "C" fn sift_sip_budget_for_kb(work_mem_kb: u64) -> u64 {
    sip_budget_for_kb(work_mem_kb)
}

/// Allocates and initializes an empty `SiftSipFilter` in host `MemoryContext` `cxt`.
///
/// # Safety
/// `cxt` must be null or a valid host `MemoryContext`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_sip_create(
    cxt: *mut HostMemCtx,
    key_type: u32,
    est_ndv: u64,
    max_bytes: u64,
) -> *mut CSiftSipFilter {
    let n_blocks = sip_blocks_for(est_ndv, max_bytes);
    let total = SIP_HDR_BYTES.saturating_add((n_blocks as usize) * SBBF_BLOCK_BYTES);
    // SAFETY: allocates aligned zeroed block in host MemoryContext via `SIFT_HOST_TRY`.
    let sip = unsafe { host_alloc_in(cxt, total, SBBF_BLOCK_BYTES, true) }.cast::<CSiftSipFilter>();
    // SAFETY: `sip` is freshly allocated and exclusively owned (null-checked).
    if let Some(f) = unsafe { sip.as_mut() } {
        f.key_type = key_type;
        f.n_blocks = n_blocks;
        f.min_key.store(i64::MAX, Ordering::Relaxed);
        f.max_key.store(i64::MIN, Ordering::Relaxed);
        f.exact_open.store(true, Ordering::Relaxed);
    }
    sip
}

/// Frees a `SiftSipFilter` allocated by `sift_sip_create`.
///
/// # Safety
/// `sip` must be null or a pointer returned by `sift_sip_create`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_sip_free(sip: *mut CSiftSipFilter) {
    if !sip.is_null() {
        // SAFETY: `sip` was allocated by `sift_host_alloc`.
        unsafe { sift_host_free(sip.cast()) };
    }
}

/// Inserts an integer key into the build-side SIP filter.
///
/// # Safety
/// `sip` must be a valid non-finalized `SiftSipFilter`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_sip_insert_i64(sip: *mut CSiftSipFilter, key: i64) {
    // SAFETY: null-checked; caller guarantees exclusive build-side access to `sip`.
    let Some(f) = (unsafe { sip.as_mut() }) else {
        return;
    };
    if key < f.min_key.load(Ordering::Relaxed) {
        f.min_key.store(key, Ordering::Relaxed);
    }
    if key > f.max_key.load(Ordering::Relaxed) {
        f.max_key.store(key, Ordering::Relaxed);
    }
    if f.exact_open.load(Ordering::Relaxed)
        && !exact_keys_insert(&mut f.exact_keys, &mut f.n_exact, key)
    {
        f.exact_open.store(false, Ordering::Relaxed);
    }
    f.n_inserted
        .store(f.n_inserted.load(Ordering::Relaxed) + 1, Ordering::Relaxed);
    let n_blocks = f.n_blocks;
    // SAFETY: `sip` has `n_blocks` SBBF blocks at `SIP_HDR_BYTES`.
    let blocks = unsafe { sip_blocks_slice_mut(sip, n_blocks) };
    sbbf_insert_words(blocks, n_blocks, hash1(key as u64));
}

/// Inserts a precomputed hash into a hash-only SIP filter.
///
/// # Safety
/// `sip` must be a valid non-finalized `SiftSipFilter`.
#[cfg(feature = "host-pg")]
pub(crate) unsafe fn sift_sip_insert_hash(sip: *mut CSiftSipFilter, hash: u64) {
    // SAFETY: null-checked; caller guarantees exclusive build-side access to `sip`.
    let Some(f) = (unsafe { sip.as_mut() }) else {
        return;
    };
    f.hash_only.store(true, Ordering::Relaxed);
    f.exact_open.store(false, Ordering::Relaxed);
    f.n_inserted
        .store(f.n_inserted.load(Ordering::Relaxed) + 1, Ordering::Relaxed);
    let n_blocks = f.n_blocks;
    // SAFETY: `sip` has `n_blocks` SBBF blocks at `SIP_HDR_BYTES`.
    let blocks = unsafe { sip_blocks_slice_mut(sip, n_blocks) };
    sbbf_insert_words(blocks, n_blocks, hash);
}

/// Computes the measured false-positive rate of the SIP filter (`sift_sip_fpr`).
///
/// # Safety
/// `sip` must be a valid `SiftSipFilter`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_sip_fpr(sip: *const CSiftSipFilter) -> f64 {
    // SAFETY: null-checked; caller guarantees valid `sip`.
    let Some(f) = (unsafe { sip.as_ref() }) else {
        return 1.0;
    };
    let flags = f.state_flags.load(Ordering::Acquire);
    let ready_exact = SIP_FLAG_READY | SIP_FLAG_HAS_EXACT;
    if (flags & ready_exact) == ready_exact {
        return 0.0;
    }
    // SAFETY: `sip` has `f.n_blocks` SBBF blocks at `SIP_HDR_BYTES`.
    let blocks = unsafe { sip_blocks_slice(sip, f.n_blocks) };
    sbbf_measure_fpr(blocks, f.n_blocks)
}

/// Finalizes the SIP filter and publishes `SIFT_SIP_FLAG_READY` with Release ordering.
///
/// # Safety
/// `sip` must be a valid `SiftSipFilter`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_sip_finalize(sip: *mut CSiftSipFilter) {
    // SAFETY: null-checked; caller guarantees valid `sip`.
    let Some(f) = (unsafe { sip.as_ref() }) else {
        return;
    };
    let n_ins = f.n_inserted.load(Ordering::Relaxed);
    let rate = if n_ins == 0 {
        0.0
    } else {
        // SAFETY: `sip` has `f.n_blocks` SBBF blocks.
        sbbf_measure_fpr(unsafe { sip_blocks_slice(sip, f.n_blocks) }, f.n_blocks)
    };
    let flags = sip_finalize_flags(
        n_ins,
        f.hash_only.load(Ordering::Relaxed),
        f.exact_open.load(Ordering::Relaxed),
        rate,
    );
    f.state_flags.store(flags, Ordering::Release);
}

/// Atomically merges `src` into shared `dst` (`sift_sip_merge_atomic`).
///
/// # Safety
/// `dst` and `src` must be valid `SiftSipFilter`s with identical `n_blocks`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_sip_merge_atomic(
    dst: *mut CSiftSipFilter,
    src: *const CSiftSipFilter,
) {
    // SAFETY: null-checked; caller guarantees valid `dst` and `src`.
    let (Some(d_ref), Some(s_ref)) = (unsafe { dst.as_ref() }, unsafe { src.as_ref() }) else {
        return;
    };
    let n_blocks = s_ref.n_blocks.min(d_ref.n_blocks);
    let n_words = (n_blocks as usize) * 8;
    // SAFETY: `dst` and `src` hold aligned `n_words` SBBF words at `SIP_HDR_BYTES`.
    let (d_words, s_words) = unsafe {
        let d_ptr = dst.cast::<u8>().add(SIP_HDR_BYTES).cast::<AtomicU32>();
        (opt_slice(d_ptr, n_words), sip_blocks_slice(src, n_blocks))
    };
    for (dw, &sw) in d_words.iter().zip(s_words.iter()) {
        if sw != 0 {
            dw.fetch_or(sw, Ordering::Relaxed);
        }
    }
    d_ref
        .min_key
        .fetch_min(s_ref.min_key.load(Ordering::Relaxed), Ordering::Relaxed);
    d_ref
        .max_key
        .fetch_max(s_ref.max_key.load(Ordering::Relaxed), Ordering::Relaxed);
    d_ref
        .n_inserted
        .fetch_add(s_ref.n_inserted.load(Ordering::Relaxed), Ordering::Relaxed);
    d_ref.exact_open.store(false, Ordering::Relaxed);
    if s_ref.hash_only.load(Ordering::Relaxed) {
        d_ref.hash_only.store(true, Ordering::Relaxed);
    }
}

/// Probes a granule zone `[zmin, zmax]` against `sip` (`sift_sip_probe_granule`).
///
/// # Safety
/// `sip` must be valid; `st` must be null or valid writable storage.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_sip_probe_granule(
    sip: *const CSiftSipFilter,
    zmin: i64,
    zmax: i64,
    st: *mut CSiftSipStats,
) -> bool {
    // SAFETY: null-checked; caller guarantees valid `sip`.
    let Some(f) = (unsafe { sip.as_ref() }) else {
        return true;
    };
    let flags = f.state_flags.load(Ordering::Acquire);
    // SAFETY: `sip` has `f.n_blocks` SBBF blocks.
    let blocks = unsafe { sip_blocks_slice(sip, f.n_blocks) };
    let Some(keep) = sip_probe_granule_eval(
        flags,
        f.hash_only.load(Ordering::Relaxed),
        f.min_key.load(Ordering::Relaxed),
        f.max_key.load(Ordering::Relaxed),
        &f.exact_keys[..usize::from(f.n_exact)],
        blocks,
        f.n_blocks,
        zmin,
        zmax,
    ) else {
        return true;
    };
    // SAFETY: `st` is null-checked before writing.
    if let Some(s) = unsafe { st.as_mut() } {
        s.granules_probed += 1;
        s.granules_pruned += u64::from(!keep);
    }
    keep
}

#[inline]
fn record_rows(st: Option<&mut CSiftSipStats>, rows_in: u16, rows_out: u16) -> u16 {
    if let Some(s) = st {
        s.rows_in += u64::from(rows_in);
        s.rows_out += u64::from(rows_out);
    }
    rows_out
}

/// Probes a batch of keys against `sip`, clearing non-matching bits in `io_mask`.
///
/// # Safety
/// `sip`, `keys`, and `io_mask` must be valid; `st` must be null or valid writable storage.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_sip_probe_vec(
    sip: *const CSiftSipFilter,
    keys: *const CSiftVec,
    io_mask: *mut u64,
    st: *mut CSiftSipStats,
) -> u16 {
    // SAFETY: null-checked pointers; caller guarantees `io_mask` covers `nw` words and `keys.data` covers `n` items.
    let (Some(f), Some(kv), st_opt) = (unsafe { sip.as_ref() }, unsafe { keys.as_ref() }, unsafe {
        st.as_mut()
    }) else {
        return 0;
    };
    if io_mask.is_null() {
        return 0;
    }
    let n = usize::from(kv.len).min(VEC_LEN);
    let nw = n.div_ceil(64);
    // SAFETY: `io_mask` holds `nw` writable words; `kv.valid` holds `nw` readable words when non-null.
    let (mask, rows_in) = unsafe {
        let mask = opt_slice_mut(io_mask, nw);
        let ri = if !kv.all_valid && !kv.valid.is_null() {
            sip_mask_and_valid(mask, opt_slice(kv.valid, nw))
        } else {
            sip_mask_popcount(mask)
        };
        (mask, ri)
    };

    let flags = f.state_flags.load(Ordering::Acquire);
    if (flags & SIP_FLAG_READY) == 0 {
        return record_rows(st_opt, rows_in, rows_in);
    }
    if (flags & SIP_FLAG_EMPTY) != 0 {
        mask.fill(0);
        return record_rows(st_opt, rows_in, 0);
    }

    // SAFETY: `sip` holds `f.n_blocks` SBBF blocks.
    let blocks = unsafe { sip_blocks_slice(sip, f.n_blocks) };

    if kv.r#type == SVEC_STRVIEW || kv.r#type == SVEC_DATUM {
        if (flags & SIP_FLAG_HAS_BLOOM) == 0 {
            return record_rows(st_opt, rows_in, rows_in);
        }
        let left = if kv.r#type == SVEC_STRVIEW {
            // SAFETY: `kv.data` holds `n` readable `CSiftStrView` elements.
            let svs = unsafe { opt_slice(kv.data.cast::<CSiftStrView>(), n) };
            sip_filter_bits(mask, n, |r| {
                // SAFETY: row `r` is valid so `svs[r]` holds valid bytes.
                let h = hash1(hash_lenpfx(unsafe { svs[r].as_bytes() }));
                sbbf_probe_words(blocks, f.n_blocks, h)
            })
        } else {
            // SAFETY: `kv.data` holds `n` readable `usize` PG UUID datum pointers.
            let datums = unsafe { opt_slice(kv.data.cast::<usize>(), n) };
            sip_filter_bits(mask, n, |r| {
                let uuid_ptr = datums[r] as *const u8;
                // SAFETY: valid non-null PG UUID datum holds `UUID_LEN` readable bytes.
                let h = hash_bytes(unsafe { opt_slice(uuid_ptr, UUID_LEN) });
                sbbf_probe_words(blocks, f.n_blocks, h)
            })
        };
        return record_rows(st_opt, rows_in, left);
    }

    let min_key = f.min_key.load(Ordering::Relaxed);
    let max_key = f.max_key.load(Ordering::Relaxed);
    let exact = &f.exact_keys[..usize::from(f.n_exact)];
    let left = if kv.r#type == SVEC_I32 {
        // SAFETY: `kv.data` holds `n` readable `i32`s.
        let xs = unsafe { opt_slice(kv.data.cast::<i32>(), n) };
        sip_probe_ints_mask(
            flags,
            min_key,
            max_key,
            exact,
            blocks,
            f.n_blocks,
            mask,
            n,
            |r| i64::from(xs[r]),
        )
    } else {
        // SAFETY: `kv.data` holds `n` readable `i64`s.
        let xs = unsafe { opt_slice(kv.data.cast::<i64>(), n) };
        sip_probe_ints_mask(
            flags,
            min_key,
            max_key,
            exact,
            blocks,
            f.n_blocks,
            mask,
            n,
            |r| xs[r],
        )
    };
    record_rows(st_opt, rows_in, left)
}

/// Probes precomputed `hashes[0..n]` against `sip` (`sift_sip_probe_hashes`).
///
/// # Safety
/// `sip`, `hashes`, and `io_mask` must be valid; `st` must be null or valid writable storage.
pub unsafe extern "C" fn sift_sip_probe_hashes(
    sip: *const CSiftSipFilter,
    hashes: *const u64,
    io_mask: *mut u64,
    n: u16,
    st: *mut CSiftSipStats,
) -> u16 {
    // SAFETY: null-checked pointers.
    let (Some(f), st_opt) = (unsafe { sip.as_ref() }, unsafe { st.as_mut() }) else {
        return 0;
    };
    if io_mask.is_null() {
        return 0;
    }
    let len = usize::from(n).min(VEC_LEN);
    let nw = len.div_ceil(64);
    // SAFETY: `io_mask` covers `nw` writable words.
    let mask = unsafe { opt_slice_mut(io_mask, nw) };
    let rows_in = sip_mask_popcount(mask);
    let flags = f.state_flags.load(Ordering::Acquire);
    if (flags & SIP_FLAG_READY) == 0 {
        return record_rows(st_opt, rows_in, rows_in);
    }
    if (flags & SIP_FLAG_EMPTY) != 0 {
        mask.fill(0);
        return record_rows(st_opt, rows_in, 0);
    }
    if (flags & SIP_FLAG_HAS_BLOOM) == 0 || hashes.is_null() {
        return record_rows(st_opt, rows_in, rows_in);
    }
    // SAFETY: `hashes` holds `len` readable `u64`s and `sip` holds `f.n_blocks` blocks.
    let (hs, blocks) = unsafe { (opt_slice(hashes, len), sip_blocks_slice(sip, f.n_blocks)) };
    let left = sip_probe_hashes_mask(blocks, f.n_blocks, hs, mask, len);
    record_rows(st_opt, rows_in, left)
}

#[inline]
unsafe fn set_adapt_op_disabled(op: *mut CSiftAdaptOp, disabled: bool) {
    // SAFETY: `op` is null-checked before writing.
    if let Some(o) = unsafe { op.as_mut() } {
        o.disabled = disabled;
    }
}

/// Adaptive batch probe with EWMA auto-disable/re-probe (`sift_sip_probe_vec_adapt`).
///
/// # Safety
/// `sip`, `ps`, `keys`, and `io_mask` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_sip_probe_vec_adapt(
    sip: *const CSiftSipFilter,
    ps: *mut CSiftSipProbeState,
    keys: *const CSiftVec,
    io_mask: *mut u64,
) -> u16 {
    // SAFETY: null-checked pointers.
    let Some(st) = (unsafe { ps.as_mut() }) else {
        return 0;
    };
    if sip.is_null() || keys.is_null() || io_mask.is_null() {
        return 0;
    }
    // SAFETY: `keys` is valid and `io_mask` covers `nw` words.
    let rows_in = unsafe {
        let n = usize::from((*keys).len).min(VEC_LEN);
        sip_mask_popcount(opt_slice(io_mask, n.div_ceil(64)))
    };
    if st.vec_disabled && !st.reprobing {
        return rows_in;
    }
    // SAFETY: forwards valid pointers; `&mut st.stats` does not alias `sip`, `keys`, or `io_mask`.
    let left = unsafe { sift_sip_probe_vec(sip, keys, io_mask, &mut st.stats) };
    if sip_adapt_update_batch(
        rows_in,
        left,
        &mut st.ewma_hit_rate,
        &mut st.batches_probed,
        st.reprobing,
        &mut st.reprobe_in,
        &mut st.reprobe_out,
        &mut st.vec_disabled,
        &mut st.granules_skipped_probe,
        &mut st.auto_disables,
        SIP_ADAPT_WARMUP_BATCHES,
        SIP_DISABLE_HIT_RATE,
    ) {
        // SAFETY: `st.op` is null-checked inside helper.
        unsafe { set_adapt_op_disabled(st.op, true) };
    }
    left
}

/// Updates adaptive SIP state at granule end (`sift_sip_adapt_granule_end`).
///
/// # Safety
/// `ps` must be a valid writable pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_sip_adapt_granule_end(ps: *mut CSiftSipProbeState) {
    // SAFETY: null-checked valid pointer.
    let Some(st) = (unsafe { ps.as_mut() }) else {
        return;
    };
    if sip_adapt_finish_granule(
        &mut st.reprobing,
        &mut st.reprobe_in,
        &mut st.reprobe_out,
        &mut st.vec_disabled,
        &mut st.ewma_hit_rate,
        &mut st.auto_reenables,
        &mut st.granules_skipped_probe,
        SIP_REENABLE_HIT_RATE,
        SIP_REPROBE_GRANULES,
    ) {
        // SAFETY: `st.op` is null-checked inside helper.
        unsafe { set_adapt_op_disabled(st.op, false) };
    }
}
