//! Live Rust replacement for `src/col/f2/cube/ent_month.c`.
//!
//! Entity-month accumulator (`SiftEntityMonthAcc`) with HLL sparse-cardinality
//! rejection, LZ4/ZSTD-framed BufFile spills, base-N run compaction, and
//! k-way heap merge into `SEC_SCOPE_ENTITY_MONTH`.

use core::cmp::Ordering;
use core::ffi::{c_char, c_void};
use core::mem::{MaybeUninit, size_of};
use core::ptr;
use core::sync::atomic::{AtomicU8, AtomicU32, Ordering as AtomicOrd};

use sift_abi::{HostBufFile, HostMemCtx, SiftErrBuf, SiftStatus};

use crate::c_host::{
    sift_host_buffile_create_temp, sift_host_buffile_read_exact, sift_host_buffile_seek,
    sift_host_buffile_write, sift_host_check_interrupts, sift_host_colz_available,
    sift_host_colz_bound, sift_host_lz4_compress, sift_host_lz4_decompress,
    sift_host_zstd_compress, sift_host_zstd_decompress,
};
use crate::f2a_cube_ffi::abi::{
    EM_HLL_M, EM_MAX_RUNS, EM_PARTS_MAX, EmFrameInC, EmKeyC, EmLeafC, EmOutC, EmSlotHdrC,
    EmSpillRunC, PG_MAX_ALLOC_SIZE, SIFT_EM_DM_WIDE_LEN, SIFT_MEAS_ASIDE, SIFT_SCOPE_MEAS_CAP,
    SIFT_SCOPE_NO_MONTH, SIFT_SLA_BINS, SIFT_SLA_FLOAT, SIFT_SLA_SKIP, SiftEmDayMasksC,
    SiftEntityMonthAccC, SiftScopeCubeAccC, SiftScopeDictMapC, SiftScopeDimC, SiftScopeGranCubeC,
    SiftScopeGranHeadC, SiftScopeLeafAggC, SiftScopeRowsC, SiftScopeRowsFullC, SiftScopeShapeC,
    StringInfoDataC, sift_f2a_buffile_close_slot, sift_f2a_buffile_close_unwind_slot,
    sift_f2a_em_budget_limit, sift_f2a_em_close_parts_mode, sift_f2a_em_gate,
    sift_f2a_em_spill_debug_log, sift_f2a_em_test_note_slot_cache_hit,
    sift_f2a_em_test_note_sparse_drop, sift_f2a_gran_source_caps, sift_f2a_gran_source_cube_direct,
    sift_f2a_gran_source_rows_direct, sift_f2a_mcxt_switch, sift_f2a_phase_visit_em,
    sift_f2a_temp_file_limit,
};
use crate::f2a_cube_ffi::cube::{
    scope_month_of, scube_init_inner, sift_rs_f2a_scube_merge, sift_rs_f2a_scube_view,
    sift_scube_free,
};
use crate::f2a_cube_ffi::cubewire::{sift_rs_f2a_scube_read_bytes, sift_rs_f2a_scube_write};
use crate::f2a_cube_ffi::dim::{
    sift_rs_f2a_scube_dim_add_row, sift_rs_f2a_scube_dim_merge_dims, sift_scube_dim_init_arr,
    sift_sdim_release, sift_sdim_sort,
};
use crate::f2a_cube_ffi::ent_month_day::{
    sift_em_dm_add_cube, sift_em_dm_add_row, sift_em_dm_decode, sift_em_dm_from_slot,
    sift_em_dm_merge, sift_em_dm_merge_slot, sift_rs_f2a_em_dm_encode,
};
use crate::f2a_cube_ffi::ent_month_part::{
    em_hash64, em_key_cmp, sift_em_hll_estimate, sift_em_live, sift_em_part_local_sparse,
    sift_rs_f2a_em_aborted, sift_rs_f2a_em_add_row_key, sift_rs_f2a_em_collapse_parts,
    sift_rs_f2a_em_drain_parts, sift_rs_f2a_em_part_open,
};
use crate::f2a_cube_ffi::ent_month_read::{
    sift_rs_f2a_em_out_emit_cube, sift_rs_f2a_em_out_finish, sift_rs_f2a_em_out_free,
    sift_rs_f2a_em_out_init,
};
use crate::f2a_cube_ffi::extrema::{
    ext_add_one2, ext_merge2, f8_add_kept, mm_any, mm_set, mm_test, shape_bin_add, time_merge,
};
use crate::f2a_cube_ffi::wire::{WireCurC, put_var, si_append, wire_unzig, wire_zig};
use crate::f2a_cube_ffi::{
    palloc, palloc_huge, palloc_in, pfree, repalloc_huge, repalloc_or_alloc, set_err,
};
use crate::flip5_agg_exec::sift_host_current_mcxt;

pub(crate) mod finish;
pub(crate) mod run_writer;
pub(crate) mod spill;

pub use finish::{
    sift_rs_f2a_em_add_cube, sift_rs_f2a_em_add_cube_map, sift_rs_f2a_em_add_row,
    sift_rs_f2a_em_add_row_map, sift_rs_f2a_em_finish, sift_rs_f2a_em_fold_granule,
    sift_rs_f2a_em_get,
};
pub use run_writer::{
    sift_em_drop, sift_em_drop_unwind, sift_em_set_part, sift_em_set_shard, sift_em_share,
    sift_rs_f2a_em_begin, sift_rs_f2a_em_flush_frame, sift_rs_f2a_em_frame_next,
    sift_rs_f2a_em_merge_slot, sift_rs_f2a_em_rehash,
};
pub use spill::sift_rs_f2a_em_spill;

use sift_abi::pg::BLCKSZ;
const EM_HLL_BITS: u32 = 11;
const EM_FRAME_BLK: usize = 64 * 1024;
const EM_CHECK_STRIDE: u32 = 256;
const EM_FAN_IN: usize = 32;
const EM_PART_MEM: usize = 2 * BLCKSZ;
const SIFT_ENT_MONTH_MIN_ROWS: u64 = 64;
use sift_abi::format::SIFT_CC_ALG_LZ4;
use sift_abi::format::SIFT_CC_ALG_ZSTD;

#[repr(C)]
#[derive(Copy, Clone, Default)]
struct EmFrameHdr {
    raw_len: u32,
    comp_len: u32,
}

#[inline]
fn mm_clear(m: &mut crate::f2a_cube_ffi::abi::SiftMeasMaskC, bit: u32) {
    m.w[(bit / 64) as usize] &= !(1u64 << (bit % 64));
}

#[inline]
fn em_u32_cnt(v: u64) -> u32 {
    if v <= u64::from(u32::MAX) {
        v as u32
    } else {
        0
    }
}

#[inline]
const fn slot_dim_slot(h: &EmSlotHdrC) -> u32 {
    h.bitfield & ((1u32 << 30) - 1)
}

#[inline]
fn set_slot_dim_slot(h: &mut EmSlotHdrC, val: u32) {
    h.bitfield = (h.bitfield & !((1u32 << 30) - 1)) | (val & ((1u32 << 30) - 1));
}

#[inline]
const fn slot_has_time(h: &EmSlotHdrC) -> bool {
    (h.bitfield & (1u32 << 30)) != 0
}

#[inline]
fn set_slot_has_time(h: &mut EmSlotHdrC, v: bool) {
    if v {
        h.bitfield |= 1u32 << 30;
    } else {
        h.bitfield &= !(1u32 << 30);
    }
}

#[inline]
fn em_slot_width(a: &SiftEntityMonthAccC) -> usize {
    a.slot_size + (a.ndim_all as usize) * size_of::<SiftScopeDimC>()
}

#[inline]
fn em_mem_used(a: &SiftEntityMonthAccC) -> usize {
    (a.cap as usize) * em_slot_width(a)
        + (a.ht_cap as usize) * size_of::<u32>()
        + a.dim_bytes
        + (a.nparts as usize) * EM_PART_MEM
}

#[inline]
fn em_hash(k: &EmKeyC) -> u32 {
    let h = em_hash64(k);
    (h ^ (h >> 32)) as u32
}

#[inline]
fn em_hll_add(hll: &mut [u8; EM_HLL_M], h: u64) {
    let reg = (h >> (64 - EM_HLL_BITS)) as usize;
    let w = h & ((1u64 << (64 - EM_HLL_BITS)) - 1);
    let rho = if w == 0 {
        (64 - EM_HLL_BITS + 1) as u8
    } else {
        (w.leading_zeros() - EM_HLL_BITS + 1) as u8
    };
    if rho > hll[reg] {
        hll[reg] = rho;
    }
}

unsafe fn em_hll_union(a: &mut SiftEntityMonthAccC) {
    // SAFETY: records phase visit.
    unsafe { sift_f2a_phase_visit_em(0) };
    if a.shared_hll.is_null() {
        return;
    }
    for i in 0..EM_HLL_M {
        // SAFETY: `a.shared_hll` has `EM_HLL_M` atomic bytes.
        let reg = unsafe { &*a.shared_hll.add(i).cast::<AtomicU8>() };
        let mut v = reg.load(AtomicOrd::Relaxed);
        while v < a.hll[i] {
            match reg.compare_exchange_weak(v, a.hll[i], AtomicOrd::Relaxed, AtomicOrd::Relaxed) {
                Ok(_) => break,
                Err(cur) => v = cur,
            }
        }
        if v > a.hll[i] {
            a.hll[i] = v;
        }
    }
}

#[inline]
fn em_too_sparse(a: &SiftEntityMonthAccC) -> bool {
    a.max_entries != u32::MAX
        // SAFETY: `a.hll` spans `EM_HLL_M` bytes.
        && unsafe { sift_em_hll_estimate(a.hll.as_ptr()) }
            > f64::from(a.max_entries) + f64::from(a.max_entries / 4)
}

#[inline]
unsafe fn em_slot_at(a: &SiftEntityMonthAccC, idx: u32) -> *mut c_char {
    // SAFETY: `idx < a.cap`.
    unsafe { a.slots.add((idx as usize) * a.slot_size) }
}

#[inline]
unsafe fn em_slot_leaves(slot: *mut c_char) -> *mut EmLeafC {
    // SAFETY: leaves follow `EmSlotHdrC`.
    unsafe { slot.add(size_of::<EmSlotHdrC>()).cast::<EmLeafC>() }
}

#[inline]
unsafe fn em_slot_dmasks(a: &SiftEntityMonthAccC, slot: *mut c_char) -> *mut u32 {
    // SAFETY: day masks follow leaves.
    unsafe {
        slot.add(size_of::<EmSlotHdrC>() + usize::from(a.shape.nmeas) * size_of::<EmLeafC>())
            .cast::<u32>()
    }
}

#[inline]
unsafe fn em_slot_bins(a: &SiftEntityMonthAccC, slot: *mut c_char, bslot: i8) -> *mut u64 {
    let dm_n = (usize::from(a.shape.nmeas) + 1) & !1usize;
    let base = size_of::<EmSlotHdrC>()
        + usize::from(a.shape.nmeas) * size_of::<EmLeafC>()
        + dm_n * size_of::<u32>();
    // SAFETY: bin counters follow 8-byte-aligned day masks.
    unsafe { slot.add(base).cast::<u64>().add((bslot as usize) * 5) }
}

#[inline]
unsafe fn em_slot_dims(a: &SiftEntityMonthAccC, dim_slot: u32) -> *mut SiftScopeDimC {
    // SAFETY: `dim_slot < a.cap`.
    unsafe { a.slot_dims.add((dim_slot as usize) * (a.ndim_all as usize)) }
}

unsafe fn em_release_dims(a: &mut SiftEntityMonthAccC, free_arr: bool) {
    if !a.slot_dims.is_null() {
        let total = (a.n as usize) * (a.ndim_all as usize);
        for i in 0..total {
            // SAFETY: `i < a.n * a.ndim_all`.
            unsafe { sift_sdim_release(a.slot_dims.add(i)) };
        }
    }
    a.dim_bytes = 0;
    if free_arr && !a.slot_dims.is_null() {
        // SAFETY: frees `a.slot_dims`.
        unsafe { pfree(a.slot_dims.cast::<c_void>()) };
        a.slot_dims = ptr::null_mut();
    }
}

fn em_time_add(h: &mut EmSlotHdrC, lo: i64, hi: i64, nn: u64, lo_c: u64, hi_c: u64) {
    let mut ht = slot_has_time(h);
    let mut tnn = u64::from(h.time_nn);
    let mut tlo = u64::from(h.time_min_cnt);
    let mut thi = u64::from(h.time_max_cnt);
    time_merge(
        &mut ht,
        &mut h.time_min,
        &mut h.time_max,
        &mut tnn,
        &mut tlo,
        &mut thi,
        true,
        lo,
        hi,
        nn,
        lo_c,
        hi_c,
    );
    set_slot_has_time(h, ht);
    h.time_nn = em_u32_cnt(tnn);
    h.time_min_cnt = em_u32_cnt(tlo);
    h.time_max_cnt = em_u32_cnt(thi);
}

#[inline]
fn ci128_add_i64(a: &mut crate::f2a_cube_ffi::abi::SiftCI128A8, v: i64) {
    let cur = (u128::from(a.hi) << 64) | u128::from(a.lo);
    let res = (cur as i128).wrapping_add(i128::from(v)) as u128;
    a.lo = res as u64;
    a.hi = (res >> 64) as u64;
}

#[inline]
fn ci128_add(
    a: &mut crate::f2a_cube_ffi::abi::SiftCI128A8,
    b: crate::f2a_cube_ffi::abi::SiftCI128A8,
) {
    let x = (u128::from(a.hi) << 64) | u128::from(a.lo);
    let y = (u128::from(b.hi) << 64) | u128::from(b.lo);
    let res = x.wrapping_add(y);
    a.lo = res as u64;
    a.hi = (res >> 64) as u64;
}

unsafe fn em_slot_to_cube(
    a: &mut SiftEntityMonthAccC,
    slot: *const c_char,
    dst: *mut SiftScopeCubeAccC,
    leaf: *mut SiftScopeLeafAggC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: initializes cube view over `leaf`.
    crate::try_status!(unsafe { sift_rs_f2a_scube_view(dst, a.shape, leaf, err) });
    // SAFETY: `slot` and `dst` are valid.
    let (h, el, dr) = unsafe {
        (
            &*slot.cast::<EmSlotHdrC>(),
            slot.add(size_of::<EmSlotHdrC>()).cast::<EmLeafC>(),
            &mut *dst,
        )
    };
    dr.row_count = h.row_count;
    dr.time_min = h.time_min;
    dr.time_max = h.time_max;
    dr.time_nn = u64::from(h.time_nn);
    dr.time_min_cnt = u64::from(h.time_min_cnt);
    dr.time_max_cnt = u64::from(h.time_max_cnt);
    dr.has_time = slot_has_time(h);
    for m in 0..u32::from(a.shape.nmeas) {
        let mi = m as usize;
        // SAFETY: `mi < a.shape.nmeas`.
        let (l, elm) = unsafe { (&mut *dr.leaf.add(mi), &*el.add(mi)) };
        let fl = mm_test(a.shape.float_meas, m);
        l.zflags = (if fl { SIFT_SLA_FLOAT } else { 0 })
            | (if mm_test(h.skip_mask, m) {
                SIFT_SLA_SKIP
            } else {
                0
            })
            | (if mm_test(h.bin_mask, m) {
                SIFT_SLA_BINS
            } else {
                0
            });
        l.nnull = elm.nnull;
        l.min = elm.min;
        l.max = elm.max;
        l.min_cnt = elm.min_cnt;
        l.max_cnt = elm.max_cnt;
        if fl {
            l.sum_f = f64::from_bits(elm.sum.lo);
        } else {
            l.sum = elm.sum;
        }
        if mm_test(h.bin_mask, m) {
            // SAFETY: reads 5 bin counters for `a.bin_slot[mi]`.
            let bn = unsafe { em_slot_bins(a, slot.cast_mut(), a.bin_slot[mi]) };
            // SAFETY: `bn` spans 5 `u64`s.
            unsafe { ptr::copy_nonoverlapping(bn, l.bin_n.as_mut_ptr(), 5) };
        }
    }
    if !a.slot_dims.is_null() {
        // SAFETY: gets slot dim array.
        let sd = unsafe { em_slot_dims(a, slot_dim_slot(h)) };
        for i in 0..(a.ndim_all as usize) {
            // SAFETY: sorts slot dim in place.
            unsafe { sift_sdim_sort(&a.shape, sd.add(i)) };
        }
        for d in 0..usize::from(a.shape.ndims) {
            // SAFETY: shallow-copies dim.
            dr.dim[d] = unsafe { *sd.add(d) };
        }
        for r in 0..usize::from(a.shape.nrollups) {
            // SAFETY: shallow-copies rollup.
            dr.rollup[r] = unsafe { *sd.add(usize::from(a.shape.ndims) + r) };
        }
    }
    SiftStatus::Ok
}

/// FFI entrypoint for `sift_em_slot_add_row`.
///
/// # Safety
/// `a`, `slot`, and `r` must be valid; `map` may be null.
pub unsafe extern "C" fn sift_rs_f2a_em_slot_add_row(
    a: *mut SiftEntityMonthAccC,
    slot: *mut c_char,
    r: *const SiftScopeRowsC,
    row: u32,
    map: *const SiftScopeDictMapC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `a`, `slot`, `r` are valid.
    let (ar, h, el, rr) = unsafe {
        (
            &mut *a,
            &mut *slot.cast::<EmSlotHdrC>(),
            em_slot_leaves(slot),
            &*r,
        )
    };
    let sh = ar.shape;
    let ri = row as usize;
    let mut valid = [false; SIFT_SCOPE_MEAS_CAP as usize];
    for m in 0..u32::from(sh.nmeas) {
        let mi = m as usize;
        valid[mi] = false;
        let state = if rr.meas_null[mi].is_null() {
            0
        } else {
            // SAFETY: `ri < rr.n`.
            unsafe { *rr.meas_null[mi].add(ri) }
        };
        if rr.meas[mi].is_null() || state == SIFT_MEAS_ASIDE {
            mm_set(&mut h.skip_mask, m);
            continue;
        }
        // SAFETY: `mi < sh.nmeas`.
        let elm = unsafe { &mut *el.add(mi) };
        if state != 0 {
            elm.nnull += 1;
            if ar.bin_slot[mi] >= 0 && ar.has_cut {
                mm_set(&mut h.bin_mask, m);
            }
            continue;
        }
        valid[mi] = true;
        // SAFETY: `ri < rr.n`.
        let v = unsafe { *rr.meas[mi].add(ri) };
        let first = h.row_count == elm.nnull;
        if mm_test(sh.float_meas, m) {
            let mut sum_f = f64::from_bits(elm.sum.lo);
            if !f8_add_kept(&mut sum_f, f64::from_bits(v as u64)) {
                mm_set(&mut h.skip_mask, m);
            }
            elm.sum.lo = sum_f.to_bits();
        } else {
            ci128_add_i64(&mut elm.sum, v);
        }
        let mut dmin2 = 0u32;
        let mut dmax2 = 0u32;
        ext_add_one2(
            &sh,
            m,
            first,
            v,
            &mut elm.min,
            &mut elm.max,
            &mut elm.min_cnt,
            &mut elm.max_cnt,
            &mut dmin2,
            &mut dmax2,
        );
        if ar.bin_slot[mi] >= 0 && ar.has_cut {
            let mut tmp = MaybeUninit::<SiftScopeLeafAggC>::zeroed();
            // SAFETY: zero-initialized POD.
            let tmp = unsafe { tmp.assume_init_mut() };
            shape_bin_add(&sh, ar.bin_cut.as_ptr(), tmp, m, v);
            if (tmp.zflags & SIFT_SLA_BINS) != 0 {
                // SAFETY: updates 5 bin counters.
                unsafe { add_slot_bins(ar, slot, h, m, ar.bin_slot[mi], &tmp.bin_n) };
            }
        }
    }
    if !ar.slot_dims.is_null() {
        // SAFETY: switches into `ar.mcxt` and adds row to slot dims.
        let old = unsafe { sift_f2a_mcxt_switch(ar.mcxt) };
        // SAFETY: updates dim groups.
        let st = unsafe {
            sift_rs_f2a_scube_dim_add_row(
                &ar.shape,
                em_slot_dims(ar, slot_dim_slot(h)),
                r,
                row,
                valid.as_ptr(),
                map,
                if ar.has_cut {
                    ar.bin_cut.as_ptr()
                } else {
                    ptr::null()
                },
                &mut ar.dim_bytes,
                err,
            )
        };
        // SAFETY: restores memory context.
        unsafe { sift_f2a_mcxt_switch(old) };
        crate::try_status!(st);
    }
    let has_t = !rr.time.is_null()
        && (rr.time_null.is_null() || {
            // SAFETY: `ri < rr.n`.
            unsafe { *rr.time_null.add(ri) == 0 }
        });
    if has_t {
        // SAFETY: `ri < rr.n`.
        let ts = unsafe { *rr.time.add(ri) };
        em_time_add(h, ts, ts, 1, 1, 1);
        // SAFETY: updates day masks.
        unsafe { sift_em_dm_add_row(h, em_slot_dmasks(ar, slot), &sh, valid.as_ptr(), ts) };
    } else {
        h.set_day_unknown(true);
    }
    h.row_count += 1;
    SiftStatus::Ok
}

unsafe fn add_slot_bins(
    a: &SiftEntityMonthAccC,
    slot: *mut c_char,
    h: &mut EmSlotHdrC,
    m: u32,
    bin_slot: i8,
    bin_n: &[u64; 5],
) {
    // SAFETY: updates 5 bin counters.
    let bn = unsafe { em_slot_bins(a, slot, bin_slot) };
    for (b, &cnt) in bin_n.iter().enumerate() {
        // SAFETY: `b < 5`.
        unsafe { *bn.add(b) += cnt };
    }
    mm_set(&mut h.bin_mask, m);
}

unsafe fn em_slot_add_cube(
    a: &mut SiftEntityMonthAccC,
    slot: *mut c_char,
    src: &SiftScopeCubeAccC,
    map: *const SiftScopeDictMapC,
    track_day: bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `slot` is valid.
    let (h, el) = unsafe { (&mut *slot.cast::<EmSlotHdrC>(), em_slot_leaves(slot)) };
    let sh = a.shape;
    for m in 0..u32::from(sh.nmeas) {
        let mi = m as usize;
        // SAFETY: `mi < sh.nmeas`.
        let (o, elm) = unsafe { (&*src.leaf.add(mi), &mut *el.add(mi)) };
        if (o.zflags & SIFT_SLA_SKIP) != 0 {
            mm_set(&mut h.skip_mask, m);
            if mm_test(sh.float_meas, m) {
                let s = f64::from_bits(elm.sum.lo) + o.sum_f;
                elm.sum.lo = s.to_bits();
            }
            continue;
        }
        let dst_has = h.row_count > elm.nnull;
        let src_has = src.row_count > o.nnull;
        let (mut dmin2, mut dmax2) = (0u32, 0u32);
        ext_merge2(
            &sh,
            m,
            dst_has,
            src_has,
            &mut elm.min,
            &mut elm.max,
            &mut elm.min_cnt,
            &mut elm.max_cnt,
            &mut dmin2,
            &mut dmax2,
            o.min,
            o.max,
            o.min_cnt,
            o.max_cnt,
            0,
            0,
        );
        elm.nnull += o.nnull;
        if mm_test(sh.float_meas, m) {
            let mut sum_f = f64::from_bits(elm.sum.lo);
            if !f8_add_kept(&mut sum_f, o.sum_f) {
                mm_set(&mut h.skip_mask, m);
            }
            elm.sum.lo = sum_f.to_bits();
        } else {
            ci128_add(&mut elm.sum, o.sum);
        }
        if a.bin_slot[mi] >= 0 {
            if (o.zflags & SIFT_SLA_BINS) != 0 && (h.row_count == 0 || mm_test(h.bin_mask, m)) {
                // SAFETY: updates 5 bin counters.
                unsafe { add_slot_bins(a, slot, h, m, a.bin_slot[mi], &o.bin_n) };
            } else {
                mm_clear(&mut h.bin_mask, m);
            }
        }
    }
    if !a.slot_dims.is_null() {
        // SAFETY: switches into `a.mcxt` and merges dims.
        let old = unsafe { sift_f2a_mcxt_switch(a.mcxt) };
        // SAFETY: merges `src` dims into slot dims.
        let st = unsafe {
            sift_rs_f2a_scube_dim_merge_dims(
                &a.shape,
                em_slot_dims(a, slot_dim_slot(h)),
                src,
                map,
                &mut a.dim_bytes,
                err,
            )
        };
        // SAFETY: restores context.
        unsafe { sift_f2a_mcxt_switch(old) };
        crate::try_status!(st);
    }
    if src.has_time {
        em_time_add(
            h,
            src.time_min,
            src.time_max,
            src.time_nn,
            src.time_min_cnt,
            src.time_max_cnt,
        );
    }
    if track_day {
        // SAFETY: updates day masks from `src`.
        unsafe { sift_em_dm_add_cube(h, em_slot_dmasks(a, slot), &sh, src) };
    }
    h.row_count += src.row_count;
    SiftStatus::Ok
}
