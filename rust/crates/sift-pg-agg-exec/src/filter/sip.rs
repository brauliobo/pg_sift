use crate::abi::vec::{CSiftStrView, SVEC_DATUM, SVEC_I32, SVEC_STRVIEW, host_alloc_in};
use crate::c::sift_host_free;
#[cfg(feature = "host-pg")]
pub use crate::filter::sip_pg::*;
use crate::guard::{opt_slice, opt_slice_mut};
use crate::shared::exec_abi_vec::CSiftVec;
use core::sync::atomic::{AtomicBool, AtomicI64, AtomicU32, AtomicU64, Ordering};
use sift_abi::HostMemCtx;
use sift_agg_exec::{
    SIP_ADAPT_WARMUP_BATCHES, SIP_DISABLE_HIT_RATE, SIP_EXACT_MAX, SIP_REENABLE_HIT_RATE,
    SIP_REPROBE_GRANULES,
};
use sift_ht::hash::{hash_bytes, hash_lenpfx, hash1};
use sift_ht::sip::{
    SIP_FLAG_EMPTY, SIP_FLAG_HAS_BLOOM, SIP_FLAG_HAS_EXACT, SIP_FLAG_READY,
    SipAdaptFinishGranuleArgs, SipAdaptUpdateBatchArgs, SipProbeGranuleEvalArgs, exact_keys_insert,
    sbbf_insert_words, sbbf_measure_fpr, sbbf_probe_words, sip_adapt_finish_granule,
    sip_adapt_update_batch, sip_blocks_for, sip_budget_for_kb, sip_filter_bits, sip_finalize_flags,
    sip_mask_and_valid, sip_mask_popcount, sip_probe_granule_eval, sip_probe_ints_mask,
};
use sift_pg_base::abi::consts::UUID_LEN;
use sift_sketches::sbbf::SBBF_BLOCK_BYTES;
use sift_vec::VEC_LEN;
/// C-ABI mirror of `SiftSipFilter` in `src/agg/planning.h`.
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
/// C-ABI mirror of `SiftSipStats` in `src/agg/planning.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftSipStats {
    pub granules_probed: u64,
    pub granules_pruned: u64,
    pub rows_in: u64,
    pub rows_out: u64,
}
/// C-ABI mirror of `SiftAdaptOp` in `src/core/runtime.h`.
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
/// C-ABI mirror of `SiftSipProbeState` in `src/agg/planning.h`.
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
    unsafe {
        let ptr = sip.byte_add(SIP_HDR_BYTES).cast::<u32>();
        opt_slice(ptr, (n_blocks as usize) * 8)
    }
}
#[inline]
unsafe fn sip_blocks_slice_mut<'a>(sip: *mut CSiftSipFilter, n_blocks: u32) -> &'a mut [u32] {
    unsafe {
        let ptr = sip.byte_add(SIP_HDR_BYTES).cast::<u32>();
        opt_slice_mut(ptr, (n_blocks as usize) * 8)
    }
}
pub extern "C" fn sift_sip_budget_for_kb(work_mem_kb: u64) -> u64 {
    sip_budget_for_kb(work_mem_kb)
}
pub unsafe extern "C" fn sift_sip_create(
    cxt: *mut HostMemCtx,
    key_type: u32,
    est_ndv: u64,
    max_bytes: u64,
) -> *mut CSiftSipFilter {
    let n_blocks = sip_blocks_for(est_ndv, max_bytes);
    let total = SIP_HDR_BYTES.saturating_add((n_blocks as usize) * SBBF_BLOCK_BYTES);
    let sip = unsafe { host_alloc_in(cxt, total, SBBF_BLOCK_BYTES, true) }.cast::<CSiftSipFilter>();
    if let Some(f) = unsafe { sip.as_mut() } {
        f.key_type = key_type;
        f.n_blocks = n_blocks;
        f.min_key.store(i64::MAX, Ordering::Relaxed);
        f.max_key.store(i64::MIN, Ordering::Relaxed);
        f.exact_open.store(true, Ordering::Relaxed);
    }
    sip
}
pub unsafe extern "C" fn sift_sip_free(sip: *mut CSiftSipFilter) {
    if !sip.is_null() {
        unsafe { sift_host_free(sip) };
    }
}
pub unsafe extern "C" fn sift_sip_insert_i64(sip: *mut CSiftSipFilter, key: i64) {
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
    let blocks = unsafe { sip_blocks_slice_mut(sip, n_blocks) };
    sbbf_insert_words(blocks, n_blocks, hash1(key as u64));
}
#[cfg(feature = "host-pg")]
pub unsafe fn sift_sip_insert_hash(sip: *mut CSiftSipFilter, hash: u64) {
    let Some(f) = (unsafe { sip.as_mut() }) else {
        return;
    };
    f.hash_only.store(true, Ordering::Relaxed);
    f.exact_open.store(false, Ordering::Relaxed);
    f.n_inserted
        .store(f.n_inserted.load(Ordering::Relaxed) + 1, Ordering::Relaxed);
    let n_blocks = f.n_blocks;
    let blocks = unsafe { sip_blocks_slice_mut(sip, n_blocks) };
    sbbf_insert_words(blocks, n_blocks, hash);
}
pub unsafe extern "C" fn sift_sip_fpr(sip: *const CSiftSipFilter) -> f64 {
    let Some(f) = (unsafe { sip.as_ref() }) else {
        return 1.0;
    };
    let flags = f.state_flags.load(Ordering::Acquire);
    let ready_exact = SIP_FLAG_READY | SIP_FLAG_HAS_EXACT;
    if (flags & ready_exact) == ready_exact {
        return 0.0;
    }
    let blocks = unsafe { sip_blocks_slice(sip, f.n_blocks) };
    sbbf_measure_fpr(blocks, f.n_blocks)
}
pub unsafe extern "C" fn sift_sip_finalize(sip: *mut CSiftSipFilter) {
    let Some(f) = (unsafe { sip.as_ref() }) else {
        return;
    };
    let n_ins = f.n_inserted.load(Ordering::Relaxed);
    let rate = if n_ins == 0 {
        0.0
    } else {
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
pub unsafe extern "C" fn sift_sip_merge_atomic(
    dst: *mut CSiftSipFilter,
    src: *const CSiftSipFilter,
) {
    let (Some(d_ref), Some(s_ref)) = (unsafe { dst.as_ref() }, unsafe { src.as_ref() }) else {
        return;
    };
    let n_blocks = s_ref.n_blocks.min(d_ref.n_blocks);
    let n_words = (n_blocks as usize) * 8;
    let (d_words, s_words) = unsafe {
        let d_ptr = dst.byte_add(SIP_HDR_BYTES).cast::<AtomicU32>();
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
pub unsafe extern "C" fn sift_sip_probe_granule(
    sip: *const CSiftSipFilter,
    zmin: i64,
    zmax: i64,
    st: *mut CSiftSipStats,
) -> bool {
    unsafe {
        let Some(f) = sip.as_ref() else {
            return true;
        };
        let flags = f.state_flags.load(Ordering::Acquire);
        let blocks = sip_blocks_slice(sip, f.n_blocks);
        let Some(keep) = sip_probe_granule_eval(SipProbeGranuleEvalArgs {
            flags,
            hash_only: f.hash_only.load(Ordering::Relaxed),
            min_key: f.min_key.load(Ordering::Relaxed),
            max_key: f.max_key.load(Ordering::Relaxed),
            exact_keys: &f.exact_keys[..usize::from(f.n_exact)],
            blocks,
            n_blocks: f.n_blocks,
            zmin,
            zmax,
        }) else {
            return true;
        };
        if let Some(s) = st.as_mut() {
            s.granules_probed += 1;
            s.granules_pruned += u64::from(!keep);
        }
        keep
    }
}
#[inline]
fn record_rows(st: Option<&mut CSiftSipStats>, rows_in: u16, rows_out: u16) -> u16 {
    if let Some(s) = st {
        s.rows_in += u64::from(rows_in);
        s.rows_out += u64::from(rows_out);
    }
    rows_out
}
pub unsafe extern "C" fn sift_sip_probe_vec(
    sip: *const CSiftSipFilter,
    keys: *const CSiftVec,
    io_mask: *mut u64,
    st: *mut CSiftSipStats,
) -> u16 {
    unsafe {
        let (Some(f), Some(kv), st_opt) = (sip.as_ref(), keys.as_ref(), st.as_mut()) else {
            return 0;
        };
        if io_mask.is_null() {
            return 0;
        }
        let n = usize::from(kv.len).min(VEC_LEN);
        let nw = n.div_ceil(64);
        let (mask, rows_in) = {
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
        let blocks = sip_blocks_slice(sip, f.n_blocks);
        if kv.r#type == SVEC_STRVIEW || kv.r#type == SVEC_DATUM {
            if (flags & SIP_FLAG_HAS_BLOOM) == 0 {
                return record_rows(st_opt, rows_in, rows_in);
            }
            let left = if kv.r#type == SVEC_STRVIEW {
                let svs = {
                    let ptr: *const CSiftStrView = kv.data.cast();
                    opt_slice(ptr, n)
                };
                sip_filter_bits(mask, n, |r| {
                    let h = hash1(hash_lenpfx(svs[r].as_bytes()));
                    sbbf_probe_words(blocks, f.n_blocks, h)
                })
            } else {
                let datums = {
                    let ptr: *const usize = kv.data.cast();
                    opt_slice(ptr, n)
                };
                sip_filter_bits(mask, n, |r| {
                    let uuid_ptr = datums[r] as *const u8;
                    let h = hash_bytes(opt_slice(uuid_ptr, UUID_LEN));
                    sbbf_probe_words(blocks, f.n_blocks, h)
                })
            };
            return record_rows(st_opt, rows_in, left);
        }
        let min_key = f.min_key.load(Ordering::Relaxed);
        let max_key = f.max_key.load(Ordering::Relaxed);
        let exact = &f.exact_keys[..usize::from(f.n_exact)];
        let left = if kv.r#type == SVEC_I32 {
            let xs = {
                let ptr: *const i32 = kv.data.cast();
                opt_slice(ptr, n)
            };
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
            let xs = {
                let ptr: *const i64 = kv.data.cast();
                opt_slice(ptr, n)
            };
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
}
#[inline]
unsafe fn set_adapt_op_disabled(op: *mut CSiftAdaptOp, disabled: bool) {
    if let Some(o) = unsafe { op.as_mut() } {
        o.disabled = disabled;
    }
}
pub unsafe extern "C" fn sift_sip_probe_vec_adapt(
    sip: *const CSiftSipFilter,
    ps: *mut CSiftSipProbeState,
    keys: *const CSiftVec,
    io_mask: *mut u64,
) -> u16 {
    unsafe {
        let Some(st) = ps.as_mut() else {
            return 0;
        };
        if sip.is_null() || keys.is_null() || io_mask.is_null() {
            return 0;
        }
        let rows_in = {
            let n = usize::from((*keys).len).min(VEC_LEN);
            sip_mask_popcount(opt_slice(io_mask, n.div_ceil(64)))
        };
        if st.vec_disabled && !st.reprobing {
            return rows_in;
        }
        let left = sift_sip_probe_vec(sip, keys, io_mask, &mut st.stats);
        if sip_adapt_update_batch(SipAdaptUpdateBatchArgs {
            rows_in,
            left,
            ewma_hit_rate: &mut st.ewma_hit_rate,
            batches_probed: &mut st.batches_probed,
            reprobing: st.reprobing,
            reprobe_in: &mut st.reprobe_in,
            reprobe_out: &mut st.reprobe_out,
            vec_disabled: &mut st.vec_disabled,
            granules_skipped_probe: &mut st.granules_skipped_probe,
            auto_disables: &mut st.auto_disables,
            warmup_batches: SIP_ADAPT_WARMUP_BATCHES,
            disable_hit_rate: SIP_DISABLE_HIT_RATE,
        }) {
            set_adapt_op_disabled(st.op, true);
        }
        left
    }
}
pub unsafe extern "C" fn sift_sip_adapt_granule_end(ps: *mut CSiftSipProbeState) {
    let Some(st) = (unsafe { ps.as_mut() }) else {
        return;
    };
    if sip_adapt_finish_granule(SipAdaptFinishGranuleArgs {
        reprobing: &mut st.reprobing,
        reprobe_in: &mut st.reprobe_in,
        reprobe_out: &mut st.reprobe_out,
        vec_disabled: &mut st.vec_disabled,
        ewma_hit_rate: &mut st.ewma_hit_rate,
        auto_reenables: &mut st.auto_reenables,
        granules_skipped_probe: &mut st.granules_skipped_probe,
        reenable_hit_rate: SIP_REENABLE_HIT_RATE,
        reprobe_granules: SIP_REPROBE_GRANULES,
    }) {
        unsafe { set_adapt_op_disabled(st.op, false) };
    }
}
