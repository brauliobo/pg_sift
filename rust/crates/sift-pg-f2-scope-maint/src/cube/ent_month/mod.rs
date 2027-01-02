use crate::f2::cube::abi::{
    EM_HLL_M, EM_MAX_RUNS, EM_PARTS_MAX, EmKeyC, EmLeafC, EmSlotHdrC, EmSpillRunC, PG_MAX_ALLOC_SIZE,
    SIFT_EM_DM_WIDE_LEN, SIFT_MEAS_ASIDE, SIFT_SCOPE_MEAS_CAP, SIFT_SCOPE_NO_MONTH, SIFT_SLA_BINS, SIFT_SLA_FLOAT,
    SIFT_SLA_SKIP, SiftEmDayMasksC, SiftEntityMonthAccC, SiftScopeCubeAccC, SiftScopeDimC, SiftScopeGranCubeC,
    SiftScopeGranHeadC, SiftScopeLeafAggC, SiftScopeRowsC, SiftScopeRowsFullC, SiftScopeShapeC,
    sift_f2a_em_budget_limit, sift_f2a_em_close_parts, sift_f2a_em_gate, sift_f2a_em_test_note_slot_cache_hit,
    sift_f2a_em_test_note_sparse_drop, sift_f2a_phase_visit_em, sift_f2a_temp_file_limit,
};
use crate::f2::cube::cube::{scope_month_of, scube_init_inner, sift_rs_f2a_scube_view};
use crate::f2::cube::cubewire::{sift_rs_f2a_scube_read_bytes, sift_rs_f2a_scube_write};
use crate::f2::cube::dim::{
    sift_rs_f2a_scube_dim_add_row, sift_rs_f2a_scube_dim_merge_dims, sift_scube_dim_init_arr, sift_sdim_release,
    sift_sdim_sort,
};
use crate::f2::cube::ent_month_day::{
    sift_em_dm_add_cube, sift_em_dm_add_row, sift_em_dm_decode, sift_em_dm_from_slot, sift_em_dm_merge,
    sift_em_dm_merge_slot, sift_rs_f2a_em_dm_encode,
};
use crate::f2::cube::ent_month_part::{
    em_hash64, em_key_cmp, sift_em_hll_estimate, sift_em_live, sift_em_part_local_sparse, sift_rs_f2a_em_aborted,
    sift_rs_f2a_em_add_row_key, sift_rs_f2a_em_collapse_parts, sift_rs_f2a_em_drain_parts, sift_rs_f2a_em_part_open,
};
use crate::f2::cube::ent_month_read::EmOut;
use crate::f2::cube::extrema::{
    ext_add_one2_raw, ext_merge2_raw, f8_add_kept, mm_any, mm_set, mm_test, shape_bin_add, time_merge,
};
use crate::f2::cube::wire::{WireCursor, put_var, wire_unzig, wire_zig};
use crate::f2::cube::{palloc_huge, palloc_in, pfree, repalloc_huge};
use core::cmp::Ordering;

use core::mem::size_of;
use core::ptr;
use core::sync::atomic::{AtomicU8, AtomicU32, Ordering as AtomicOrd};
use sift_abi::{HostMemCtx, SiftStatus};
use sift_pg_base::zero::FromZeros;
pub(crate) mod finish;
pub(crate) mod run_writer;
pub(crate) mod spill;
pub(in crate::cube) use finish::{
    sift_rs_f2a_em_add_row_map, sift_rs_f2a_em_finish, sift_rs_f2a_em_fold_granule, sift_rs_f2a_em_get,
};
pub(crate) use run_writer::{
    sift_em_drop, sift_em_set_part, sift_em_set_shard, sift_em_share, sift_rs_f2a_em_begin, sift_rs_f2a_em_flush_frame,
    sift_rs_f2a_em_rehash,
};
use sift_abi::pg::BLCKSZ;
pub use spill::sift_rs_f2a_em_spill;
const EM_HLL_BITS: u32 = 11;
const EM_FRAME_BLK: usize = 64 * 1024;
use crate::f2::consts::EM_CHECK_STRIDE;
const EM_FAN_IN: usize = 32;
use crate::f2::consts::EM_PART_MEM;
use crate::f2::cube::common::SIFT_ENT_MONTH_MIN_ROWS;
use sift_abi::format::SIFT_CC_ALG_ZSTD;
#[inline]
fn mm_clear(m: &mut crate::f2::cube::abi::SiftMeasMaskC, bit: u32) {
    m.w[(bit / 64) as usize] &= !(1u64 << (bit % 64));
}
#[inline]
fn em_u32_cnt(v: u64) -> u32 {
    if v <= u64::from(u32::MAX) { v as u32 } else { 0 }
}
#[inline]
pub(crate) const fn slot_dim_slot(h: &EmSlotHdrC) -> u32 {
    h.bitfield & ((1u32 << 30) - 1)
}
#[inline]
pub(crate) fn set_slot_dim_slot(h: &mut EmSlotHdrC, val: u32) {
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
    let rho = if w == 0 { (64 - EM_HLL_BITS + 1) as u8 } else { (w.leading_zeros() - EM_HLL_BITS + 1) as u8 };
    if rho > hll[reg] {
        hll[reg] = rho;
    }
}
fn em_hll_union(a: &mut SiftEntityMonthAccC) {
    sift_f2a_phase_visit_em(0);
    if a.shared_hll.is_null() {
        return;
    }
    // Union only part-agnostic `(entity, month, is_excl)` HLLs across parallel
    // workers so cross-partition entity splitting never pollutes `shared_hll`
    // and falsely drops `entity_month` after a worker collapses `part_id`.
    let dst = if a.drop_part_id { &mut a.hll } else { &mut a.global_hll };
    let shared = a.shared_hll.cast::<AtomicU8>();
    for (i, reg) in unsafe { sift_pg_base::guard::opt_slice(shared, EM_HLL_M) }.iter().enumerate() {
        let v = reg.fetch_max(dst[i], AtomicOrd::Relaxed);
        if v > dst[i] {
            dst[i] = v;
        }
    }
}
#[inline]
fn em_too_sparse(a: &SiftEntityMonthAccC) -> bool {
    if a.max_entries == u32::MAX {
        return false;
    }
    let lim = f64::from(a.max_entries) + f64::from(a.max_entries / 4);

    sift_em_hll_estimate(&a.hll[..EM_HLL_M]) > lim
        || (!a.drop_part_id && sift_em_hll_estimate(&a.global_hll[..EM_HLL_M]) > lim)
}
pub(in crate::cube) fn em_slot_at(a: &SiftEntityMonthAccC, idx: u32) -> &EmSlotHdrC {
    let off = idx as usize * a.slot_size;
    // SAFETY: `a.slots` holds `a.cap` slots of `a.slot_size` bytes aligned for `EmSlotHdrC`.
    unsafe { &*sift_pg_base::guard::opt_slice(a.slots, (a.cap as usize) * a.slot_size)[off..].as_ptr().cast() }
}
pub(in crate::cube) fn em_slot_header_mut(a: &mut SiftEntityMonthAccC, idx: u32) -> &mut EmSlotHdrC {
    let off = idx as usize * a.slot_size;
    // SAFETY: `a.slots` holds `a.cap` slots of `a.slot_size` bytes aligned for `EmSlotHdrC`.
    unsafe {
        &mut *sift_pg_base::guard::opt_slice_mut(a.slots, (a.cap as usize) * a.slot_size)[off..].as_mut_ptr().cast()
    }
}
struct EntityMonthSlot<'a> {
    hdr: &'a mut EmSlotHdrC,
    bin_slots: &'a [i8],
    cut: &'a [[f64; 2]],
    leaves: &'a mut [EmLeafC],
    days: &'a mut [u32],
    bins: &'a mut [[u64; 5]],
}
impl EntityMonthSlot<'_> {
    fn at(a: &mut SiftEntityMonthAccC, idx: u32) -> EntityMonthSlot<'_> {
        let ssz = a.slot_size;
        let off = idx as usize * ssz;
        let n = usize::from(a.shape.nmeas);
        let nbins = usize::from(a.nbins);
        let hdr_sz = size_of::<EmSlotHdrC>();
        let leaves_sz = n * size_of::<EmLeafC>();
        let days_slots = (n + 1) & !1;
        let days_sz = days_slots * size_of::<u32>();
        // SAFETY: `a.slots` holds `a.cap` aligned slots with layout `EmSlotHdrC | [EmLeafC; n] | [u32; (n+1)&!1] | [[u64; 5]; nbins]`.
        unsafe {
            let slot = &mut sift_pg_base::guard::opt_slice_mut(a.slots, (a.cap as usize) * ssz)[off..off + ssz];
            let (hdr_b, rest) = slot.split_at_mut(hdr_sz);
            let (leaves_b, rest) = rest.split_at_mut(leaves_sz);
            let (days_b, bins_b) = rest.split_at_mut(days_sz);
            EntityMonthSlot {
                hdr: &mut *hdr_b.as_mut_ptr().cast(),
                bin_slots: &a.bin_slot,
                cut: &a.bin_cut,
                leaves: sift_pg_base::guard::opt_slice_mut(leaves_b.as_mut_ptr().cast(), n),
                days: sift_pg_base::guard::opt_slice_mut(days_b.as_mut_ptr().cast(), n),
                bins: sift_pg_base::guard::opt_slice_mut(bins_b.as_mut_ptr().cast(), nbins),
            }
        }
    }
}
fn em_slot_dims(a: &mut SiftEntityMonthAccC, idx: u32) -> &mut [SiftScopeDimC] {
    let n = a.ndim_all as usize;
    let start = idx as usize * n;
    // SAFETY: `a.slot_dims` holds `a.cap * n` `SiftScopeDimC` entries.
    unsafe { &mut sift_pg_base::guard::opt_slice_mut(a.slot_dims, (a.cap as usize) * n)[start..start + n] }
}
fn em_release_dims(a: &mut SiftEntityMonthAccC, free_arr: bool) {
    unsafe {
        if !a.slot_dims.is_null() {
            let total = (a.n as usize) * (a.ndim_all as usize);
            for dim in sift_pg_base::guard::opt_slice_mut(a.slot_dims, total) {
                sift_sdim_release(dim);
            }
        }
        a.dim_bytes = 0;
        if free_arr && !a.slot_dims.is_null() {
            pfree(a.slot_dims);
            a.slot_dims = ptr::null_mut();
        }
    }
}
fn em_time_add(h: &mut EmSlotHdrC, lo: i64, hi: i64, nn: u64, lo_c: u64, hi_c: u64) {
    let mut ht = slot_has_time(h);
    let mut tnn = u64::from(h.time_nn);
    let mut tlo = u64::from(h.time_min_cnt);
    let mut thi = u64::from(h.time_max_cnt);
    time_merge(&mut ht, &mut h.time_min, &mut h.time_max, &mut tnn, &mut tlo, &mut thi, true, lo, hi, nn, lo_c, hi_c);
    set_slot_has_time(h, ht);
    h.time_nn = em_u32_cnt(tnn);
    h.time_min_cnt = em_u32_cnt(tlo);
    h.time_max_cnt = em_u32_cnt(thi);
}
#[inline]
fn ci128_add_i64(a: &mut crate::f2::cube::abi::SiftCI128A8, v: i64) {
    let cur = (u128::from(a.hi) << 64) | u128::from(a.lo);
    let res = (cur as i128).wrapping_add(i128::from(v)) as u128;
    a.lo = res as u64;
    a.hi = (res >> 64) as u64;
}
#[inline]
fn ci128_add(a: &mut crate::f2::cube::abi::SiftCI128A8, b: crate::f2::cube::abi::SiftCI128A8) {
    let x = (u128::from(a.hi) << 64) | u128::from(a.lo);
    let y = (u128::from(b.hi) << 64) | u128::from(b.lo);
    let res = x.wrapping_add(y);
    a.lo = res as u64;
    a.hi = (res >> 64) as u64;
}
fn em_slot_to_cube(
    a: &mut SiftEntityMonthAccC,
    idx: u32,
    dst: &mut SiftScopeCubeAccC,
    leaf: &mut [SiftScopeLeafAggC],
) -> Result<(), sift_host::SiftError> {
    {
        sift_rs_f2a_scube_view(dst, a.shape, leaf)?;
        let sh = a.shape;
        let EntityMonthSlot { hdr: h, leaves: el_slice, bins, bin_slots, .. } = EntityMonthSlot::at(a, idx);
        let dr = dst;
        dr.row_count = h.row_count;
        dr.time_min = h.time_min;
        dr.time_max = h.time_max;
        dr.time_nn = u64::from(h.time_nn);
        dr.time_min_cnt = u64::from(h.time_min_cnt);
        dr.time_max_cnt = u64::from(h.time_max_cnt);
        dr.has_time = slot_has_time(h);

        let mut dr_view = crate::f2::cube::views::CubeAccViewMut::new(dr);
        for (mi, (l, elm)) in dr_view.measures_mut().iter_mut().zip(el_slice.iter()).enumerate() {
            let m = mi as u32;
            let fl = mm_test(sh.float_meas, m);
            l.zflags = (if fl { SIFT_SLA_FLOAT } else { 0 })
                | (if mm_test(h.skip_mask, m) { SIFT_SLA_SKIP } else { 0 })
                | (if mm_test(h.bin_mask, m) { SIFT_SLA_BINS } else { 0 });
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
                l.bin_n = bins[bin_slots[mi] as usize];
            }
        }
        let dim = slot_dim_slot(h);
        if !a.slot_dims.is_null() {
            let source = em_slot_dims(a, dim);
            let dest = dr.dim[..usize::from(sh.ndims)].iter_mut().chain(&mut dr.rollup[..usize::from(sh.nrollups)]);
            for (view, dim) in dest.zip(source) {
                sift_sdim_sort(&sh, dim);
                view.ngroups = dim.ngroups;
                view.nk = dim.nk;
                view.overflow = dim.overflow;
                view.groups = dim.groups;
            }
        }
        Ok(())
    }
}
pub(in crate::cube) fn sift_rs_f2a_em_slot_add_row(
    a: &mut SiftEntityMonthAccC,
    idx: u32,
    r: &SiftScopeRowsC,
    row: u32,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let (ar, rr) = (a, r);
        let sh = ar.shape;
        let has_cut = ar.has_cut;

        let EntityMonthSlot { hdr: h, leaves: el, days, bins, bin_slots, cut } = EntityMonthSlot::at(ar, idx);
        let ri = row as usize;
        let mut valid = [false; SIFT_SCOPE_MEAS_CAP as usize];
        for m in 0..u32::from(sh.nmeas) {
            let mi = m as usize;
            valid[mi] = false;
            let state = if rr.meas_null[mi].is_null() {
                0
            } else {
                sift_pg_base::guard::opt_slice(rr.meas_null[mi], rr.n as usize)[ri]
            };
            if rr.meas[mi].is_null() || state == SIFT_MEAS_ASIDE {
                mm_set(&mut h.skip_mask, m);
                continue;
            }
            let elm = &mut el[mi];
            if state != 0 {
                elm.nnull += 1;
                if bin_slots[mi] >= 0 && has_cut {
                    mm_set(&mut h.bin_mask, m);
                }
                continue;
            }
            valid[mi] = true;
            let v = sift_pg_base::guard::opt_slice(rr.meas[mi], rr.n as usize)[ri];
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
            ext_add_one2_raw(
                mm_test(sh.float_meas, m),
                first,
                v,
                &mut elm.min,
                &mut elm.max,
                &mut elm.min_cnt,
                &mut elm.max_cnt,
                &mut dmin2,
                &mut dmax2,
            );
            if bin_slots[mi] >= 0 && has_cut {
                let mut tmp: SiftScopeLeafAggC = FromZeros::new_zeroed();
                let tmp = &mut tmp;
                shape_bin_add(&sh, cut, tmp, m, v);
                if (tmp.zflags & SIFT_SLA_BINS) != 0 {
                    add_slot_bins(&mut bins[bin_slots[mi] as usize], h, m, &tmp.bin_n);
                }
            }
        }
        let has_t = !rr.time.is_null()
            && (rr.time_null.is_null() || { sift_pg_base::guard::opt_slice(rr.time_null, rr.n as usize)[ri] == 0 });
        if has_t {
            let ts = sift_pg_base::guard::opt_slice(rr.time, rr.n as usize)[ri];
            em_time_add(h, ts, ts, 1, 1, 1);
            sift_em_dm_add_row(h, days, &valid, ts);
        } else {
            h.set_day_unknown(true);
        }
        h.row_count += 1;
        let dim = slot_dim_slot(h);
        if !ar.slot_dims.is_null() {
            let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(ar.mcxt);
            let mut dim_bytes = ar.dim_bytes;
            let n = ar.ndim_all as usize;
            let start = dim as usize * n;
            let dims = &mut sift_pg_base::guard::opt_slice_mut(ar.slot_dims, (ar.cap as usize) * n)[start..start + n];
            let st = sift_rs_f2a_scube_dim_add_row(
                &sh,
                dims,
                r,
                row,
                &valid,
                if has_cut { &ar.bin_cut } else { &[] },
                Some(&mut dim_bytes),
            );
            ar.dim_bytes = dim_bytes;
            drop(_mcxt);
            st?;
        }
        Ok(())
    }
}
fn add_slot_bins(bins: &mut [u64; 5], h: &mut EmSlotHdrC, m: u32, counts: &[u64; 5]) {
    for (bin, n) in bins.iter_mut().zip(counts) {
        *bin += n;
    }
    mm_set(&mut h.bin_mask, m);
}
fn em_slot_add_cube(
    a: &mut SiftEntityMonthAccC,
    idx: u32,
    src: &SiftScopeCubeAccC,
    track_day: bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let sh = a.shape;
        let EntityMonthSlot { hdr: h, leaves: el, days, bins, bin_slots, .. } = EntityMonthSlot::at(a, idx);
        for m in 0..u32::from(sh.nmeas) {
            let mi = m as usize;
            let (o, elm) = (&sift_pg_base::guard::opt_slice(src.leaf, (sh.nmeas) as usize)[mi], &mut el[mi]);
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
            ext_merge2_raw(
                mm_test(sh.float_meas, m),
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
            if bin_slots[mi] >= 0 {
                if (o.zflags & SIFT_SLA_BINS) != 0 && (h.row_count == 0 || mm_test(h.bin_mask, m)) {
                    add_slot_bins(&mut bins[bin_slots[mi] as usize], h, m, &o.bin_n);
                } else {
                    mm_clear(&mut h.bin_mask, m);
                }
            }
        }
        if src.has_time {
            em_time_add(h, src.time_min, src.time_max, src.time_nn, src.time_min_cnt, src.time_max_cnt);
        }
        if track_day {
            sift_em_dm_add_cube(h, days, src);
        }
        h.row_count += src.row_count;
        let dim = slot_dim_slot(h);
        if !a.slot_dims.is_null() {
            let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(a.mcxt);
            let mut dim_bytes = a.dim_bytes;
            let dims = em_slot_dims(a, dim);
            let st = sift_rs_f2a_scube_dim_merge_dims(&sh, dims, src, Some(&mut dim_bytes));
            a.dim_bytes = dim_bytes;
            drop(_mcxt);
            st?;
        }
        Ok(())
    }
}
