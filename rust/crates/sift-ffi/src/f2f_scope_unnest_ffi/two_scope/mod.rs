//! Live C-ABI FFI exports for `src/col/f2/agg/two_scope/*`.

pub mod exec_bind;
pub mod exec_collect;
pub mod exec_emit;
pub mod exec_plan;

use core::ffi::c_void;
use core::mem::size_of;
use core::ptr;
use core::slice;

use sift_f2_agg::two_scope::{
    AggAccC, DaySpan, DimGroupRecord, DimSetSpec, SIFT_SCOPE_LIST_ENUM_MAX, ScopeMonthWindowC,
    TwoScopeAccPlanC, TwoScopeDimCollector, TwoScopeDimFilter, build_one_group_acc,
    intersect_day_spans, merge_day_spans, month_bounds_for_ent_month, parse_date_pred_spans,
    window_from_days,
};
use sift_f2_cube::shape::SIFT_SCOPE_DIMS_CAP;

use crate::agg_exec_f2_ffi::{CSiftVec, SVEC_BOOL, SVEC_DATUM, SVEC_F64, SVEC_I32, SVEC_STRVIEW};
use crate::f2_storage::cube::{
    SiftCI128A8, SiftScopeCubeAccC, SiftScopeDimC, SiftScopeGroupBinsC, SiftScopeGroupExtC,
    SiftScopeGroupMC, SiftScopeLeafAggC, SiftScopeShapeC,
};

#[inline]
const fn ci128_to_i128(x: SiftCI128A8) -> i128 {
    ((x.hi as u128) << 64 | (x.lo as u128)) as i128
}

#[inline]
const fn i128_to_ci128(v: i128) -> SiftCI128A8 {
    SiftCI128A8 {
        lo: v as u64,
        hi: ((v as u128) >> 64) as u64,
    }
}

/// C-ABI mirror of `TwoEmitGroup` (`src/col/f2/agg/two_scope/int.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct TwoEmitGroupC {
    pub neids: u32,
    pub period_row: u32,
    pub month_bucket: i32,
    pub dim_keys: [i64; SIFT_SCOPE_DIMS_CAP],
    pub cnt: u64,
    pub avg_leaf: SiftScopeLeafAggC,
    pub cnt_leaf: SiftScopeLeafAggC,
    pub enum_leaf: [SiftScopeLeafAggC; SIFT_SCOPE_LIST_ENUM_MAX],
    pub has_bins: bool,
    pub avg_bins: SiftScopeGroupBinsC,
    pub has_minmax: bool,
    pub min_bits: i64,
    pub max_bits: i64,
}

/// C-ABI descriptor for one dim filter passed from `two_scope/pg_bridge.c`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct TwoScopeDimFilterC {
    pub dim: i32,
    pub op: u32,
    pub is_str: bool,
    pub ival: i64,
    pub str_code: i64,
    pub str_missing: bool,
    pub set_vals: *const i64,
    pub set_n: i32,
    pub set_has_null: bool,
    pub set_missing: bool,
    pub set_empty: bool,
}

/// C-ABI descriptor for list-measure slot mapping during `collect_dim_groups`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct TwoScopeCollectDescC {
    pub avg_slot: i32,
    pub cnt_slot: i32,
    pub nenums: i32,
    pub enum_slots: [i32; SIFT_SCOPE_LIST_ENUM_MAX],
    pub list_need_mask: u32,
    pub used_enum_mask: u32,
    pub out_dim_mask: u32,
    pub str_out_dim_mask: u32,
    pub need_bins: bool,
    pub need_minmax: bool,
    pub period_row: u32,
    pub month_bucket: i32,
}

/// Opaque handle returned to C for entity-month distinct dedup after `collect_dim_groups`.
#[derive(Debug)]
pub struct TwoScopeCollectorHandle {
    collector: TwoScopeDimCollector,
}

fn shape_rec_layout(shape: &SiftScopeShapeC, nk: u32) -> (usize, usize, usize, usize) {
    let keys_off = 0usize;
    let _ = keys_off;
    let cnt_off = (nk as usize) * size_of::<i64>();
    let gm_off = cnt_off + size_of::<u64>();
    let gm_bytes = usize::from(shape.nmeas) * size_of::<SiftScopeGroupMC>();
    let ge_off = gm_off + gm_bytes;
    let ge_bytes = if shape.minmax {
        usize::from(shape.nmeas) * size_of::<SiftScopeGroupExtC>()
    } else {
        0
    };
    let gb_off = ge_off + ge_bytes;
    let nbins = if shape.dim_bins {
        let mut pop = 0usize;
        for w in shape.bin_meas.w {
            pop += w.count_ones() as usize;
        }
        pop
    } else {
        0
    };
    let gb_bytes = nbins * size_of::<SiftScopeGroupBinsC>();
    let rec_size = gb_off + gb_bytes;
    (gm_off, ge_off, gb_off, rec_size)
}

fn shape_bin_ord(shape: &SiftScopeShapeC, slot: u32) -> usize {
    let w_idx = (slot / 64) as usize;
    let bit = slot & 63;
    let mut pop = 0usize;
    for w in shape.bin_meas.w.iter().take(w_idx) {
        pop += w.count_ones() as usize;
    }
    if w_idx < shape.bin_meas.w.len() && bit > 0 {
        let mask = (1u64 << bit) - 1;
        pop += (shape.bin_meas.w[w_idx] & mask).count_ones() as usize;
    }
    pop
}

fn shape_bin_test(shape: &SiftScopeShapeC, slot: u32) -> bool {
    let w_idx = (slot / 64) as usize;
    let bit = slot & 63;
    w_idx < shape.bin_meas.w.len() && ((shape.bin_meas.w[w_idx] >> bit) & 1) != 0
}

unsafe fn convert_filters<'a>(
    raw: *const TwoScopeDimFilterC,
    n: i32,
) -> Vec<TwoScopeDimFilter<'a>> {
    if raw.is_null() || n <= 0 {
        return Vec::new();
    }
    // SAFETY: caller guarantees `raw` points to `n` valid `TwoScopeDimFilterC` entries.
    let slice_in = unsafe { slice::from_raw_parts(raw, n as usize) };
    let mut out = Vec::with_capacity(slice_in.len());
    for f in slice_in {
        // SAFETY: caller guarantees `f.set_vals` holds `f.set_n as usize` readable elements when non-null.
        let vals = unsafe { crate::guard::opt_slice(f.set_vals, f.set_n as usize) };
        out.push(TwoScopeDimFilter {
            dim: f.dim.max(0) as usize,
            op: f.op,
            is_str: f.is_str,
            ival: f.ival,
            str_code: f.str_code,
            str_missing: f.str_missing,
            set: DimSetSpec {
                vals,
                has_null: f.set_has_null,
                missing: f.set_missing,
                empty: f.set_empty,
            },
        });
    }
    out
}

/// # Safety
/// `sp` must point to `n` writable `DaySpan` elements when `n > 0`.
pub unsafe extern "C" fn sift_rs_two_scope_merge_day_spans(sp: *mut DaySpan, n: i32) -> i32 {
    if sp.is_null() || n <= 0 {
        return 0;
    }
    // SAFETY: caller guarantees `sp` is valid for `n` elements.
    let s = unsafe { slice::from_raw_parts_mut(sp, n as usize) };
    merge_day_spans(s) as i32
}

/// # Safety
/// `a`, `b`, and `out` must be valid for `na`, `nb`, and `max_out` elements respectively.
pub unsafe extern "C" fn sift_rs_two_scope_intersect_day_spans(
    a: *const DaySpan,
    na: i32,
    b: *const DaySpan,
    nb: i32,
    out: *mut DaySpan,
    max_out: i32,
) -> i32 {
    if na <= 0 || nb <= 0 || a.is_null() || b.is_null() {
        return 0;
    }
    if out.is_null() || max_out <= 0 {
        return -1;
    }
    // SAFETY: caller guarantees `a` and `b` are valid for `na` and `nb`.
    let sa = unsafe { slice::from_raw_parts(a, na as usize) };
    // SAFETY: caller guarantees `b` is valid for `nb`.
    let sb = unsafe { slice::from_raw_parts(b, nb as usize) };
    let Some(res) = intersect_day_spans(sa, sb, max_out as usize) else {
        return -1;
    };
    // SAFETY: caller guarantees `out` has capacity `max_out >= res.len()`.
    unsafe {
        ptr::copy_nonoverlapping(res.as_ptr(), out, res.len());
    }
    res.len() as i32
}

/// # Safety
/// `vals` must point to `nvals` `i64`s; `out` must hold at least `max_out` `DaySpan`s; `nout` must be valid.
pub unsafe extern "C" fn sift_rs_two_scope_parse_time_pred(
    op: u32,
    vals: *const i64,
    nvals: i32,
    date_nobegin: i64,
    date_noend: i64,
    out: *mut DaySpan,
    max_out: i32,
    nout: *mut i32,
) -> bool {
    if vals.is_null() || nvals <= 0 || out.is_null() || max_out <= 0 || nout.is_null() {
        return false;
    }
    // SAFETY: caller guarantees `vals` has `nvals` valid elements.
    let v = unsafe { slice::from_raw_parts(vals, nvals as usize) };
    let Some(res) = parse_date_pred_spans(op, v, date_nobegin, date_noend, max_out as usize) else {
        return false;
    };
    // SAFETY: caller guarantees `out` has capacity `max_out >= res.len()` and `nout` is writable.
    unsafe {
        ptr::copy_nonoverlapping(res.as_ptr(), out, res.len());
        *nout = res.len() as i32;
    }
    true
}

/// # Safety
/// `s` and `out` must be valid pointers.
pub unsafe extern "C" fn sift_rs_two_scope_window_from_days(
    s: *const DaySpan,
    unit: i64,
    out: *mut ScopeMonthWindowC,
) {
    if s.is_null() || out.is_null() {
        return;
    }
    // SAFETY: caller guarantees `s` and `out` are valid pointers.
    unsafe {
        *out = window_from_days(*s, unit);
    }
}

/// # Safety
/// `spans` must hold `nspans` elements; `mo_lo` and `mo_hi` must be valid writable pointers.
pub unsafe extern "C" fn sift_rs_two_scope_month_bounds_ent_month(
    spans: *const DaySpan,
    nspans: i32,
    mo_lo: *mut i32,
    mo_hi: *mut i32,
) -> bool {
    if spans.is_null() || nspans <= 0 || mo_lo.is_null() || mo_hi.is_null() {
        return false;
    }
    // SAFETY: caller guarantees `spans` holds `nspans` valid elements.
    let sl = unsafe { slice::from_raw_parts(spans, nspans as usize) };
    let Some((lo, hi)) = month_bounds_for_ent_month(sl) else {
        return false;
    };
    // SAFETY: caller guarantees `mo_lo` and `mo_hi` are writable.
    unsafe {
        *mo_lo = lo;
        *mo_hi = hi;
    }
    true
}

/// Collects and hash-folds all dim groups of `sd` into a Rust `TwoScopeCollectorHandle`
/// and writes `TwoEmitGroupC` rows into `out_groups` (capacity >= `sd.ngroups`).
///
/// # Safety
/// All non-null pointers must satisfy their documented sizes and lifetimes.
pub unsafe extern "C" fn sift_rs_two_scope_collect_dim_groups(
    cube: *const SiftScopeCubeAccC,
    sd: *const SiftScopeDimC,
    nk: u32,
    dim_slot: *const i32,
    desc: *const TwoScopeCollectDescC,
    filters: *const TwoScopeDimFilterC,
    nfilters: i32,
    out_groups: *mut TwoEmitGroupC,
    ngroups_out: *mut u32,
    handle_out: *mut *mut c_void,
) -> bool {
    if cube.is_null()
        || sd.is_null()
        || dim_slot.is_null()
        || desc.is_null()
        || out_groups.is_null()
        || ngroups_out.is_null()
    {
        return false;
    }
    // SAFETY: caller guarantees valid `cube`, `sd`, `desc`, and `dim_slot[SIFT_SCOPE_DIMS_CAP]`.
    let c = unsafe { &*cube };
    // SAFETY: caller guarantees valid `sd`.
    let dim = unsafe { &*sd };
    // SAFETY: caller guarantees valid `desc`.
    let d = unsafe { &*desc };
    let mut dslot = [-1i32; SIFT_SCOPE_DIMS_CAP];
    // SAFETY: `dim_slot` has `SIFT_SCOPE_DIMS_CAP` entries.
    let dslot_in = unsafe { slice::from_raw_parts(dim_slot, SIFT_SCOPE_DIMS_CAP) };
    dslot.copy_from_slice(dslot_in);

    if d.avg_slot < 0 || (d.avg_slot as u32) >= u32::from(c.shape.nmeas) {
        return false;
    }
    let avg_slot = d.avg_slot as usize;
    let bin_ord = if d.need_bins {
        if !c.shape.dim_bins || !shape_bin_test(&c.shape, d.avg_slot as u32) {
            return false;
        }
        shape_bin_ord(&c.shape, d.avg_slot as u32)
    } else {
        0
    };
    let (gm_off, ge_off, gb_off, rec_size) = shape_rec_layout(&c.shape, nk);
    // SAFETY: caller guarantees valid filter descriptors.
    let flts = unsafe { convert_filters(filters, nfilters) };
    let mut collector = TwoScopeDimCollector::new(d.out_dim_mask, dim.ngroups as usize);
    let need_cnt = d.cnt_slot >= 0
        && (d.cnt_slot as u32) < u32::from(c.shape.nmeas)
        && ((d.list_need_mask >> (d.cnt_slot as u32)) & 1) != 0;

    for i in 0..(dim.ngroups as usize) {
        // SAFETY: `dim.groups` holds `dim.ngroups` contiguous records of `rec_size` bytes.
        let rec_ptr = unsafe { dim.groups.cast::<u8>().add(i * rec_size) };
        // SAFETY: first `nk * 8` bytes are `i64` keys.
        let keys = unsafe { slice::from_raw_parts(rec_ptr.cast::<i64>(), nk as usize) };
        // SAFETY: `u64` row count immediately follows keys.
        let cnt = unsafe { *rec_ptr.add((nk as usize) * size_of::<i64>()).cast::<u64>() };
        // SAFETY: `gm` array of `shape.nmeas` entries starts at `gm_off`.
        let gm = unsafe {
            slice::from_raw_parts(
                rec_ptr.add(gm_off).cast::<SiftScopeGroupMC>(),
                usize::from(c.shape.nmeas),
            )
        };
        let avg_m = &gm[avg_slot];
        // SAFETY: `avg_slot` is a float measure in list_meas.
        let avg_sum_f = unsafe { avg_m.val.sum_f };
        let cnt_sum = if need_cnt {
            // SAFETY: `cnt_slot` is an integer sum measure in list_meas.
            ci128_to_i128(unsafe { gm[d.cnt_slot as usize].val.sum })
        } else {
            0
        };
        let mut enum_sums = [0i128; SIFT_SCOPE_LIST_ENUM_MAX];
        let nenums = d.nenums.clamp(0, SIFT_SCOPE_LIST_ENUM_MAX as i32) as usize;
        for (e, dst) in enum_sums.iter_mut().enumerate().take(nenums) {
            if ((d.used_enum_mask >> e) & 1) != 0 {
                let es = d.enum_slots[e] as usize;
                // SAFETY: enum slot is an integer sum measure.
                *dst = ci128_to_i128(unsafe { gm[es].val.sum });
            }
        }
        let bins = if d.need_bins {
            // SAFETY: `gb` array starts at `gb_off` and `bin_ord < nbins`.
            let gb = unsafe {
                &*rec_ptr
                    .add(gb_off)
                    .cast::<SiftScopeGroupBinsC>()
                    .add(bin_ord)
            };
            Some(gb.bin_n)
        } else {
            None
        };
        let minmax = if d.need_minmax && c.shape.minmax {
            // SAFETY: `ge` array starts at `ge_off` and has `nmeas` entries.
            let ge = unsafe {
                &*rec_ptr
                    .add(ge_off)
                    .cast::<SiftScopeGroupExtC>()
                    .add(avg_slot)
            };
            Some((ge.min, ge.max))
        } else {
            None
        };
        let rec = DimGroupRecord {
            keys,
            cnt,
            avg_nn: avg_m.nn,
            avg_sum_f,
            cnt_sum,
            enum_sums,
            bins,
            minmax,
        };
        if collector
            .add_record(
                &rec,
                &dslot,
                d.str_out_dim_mask,
                &flts,
                d.period_row,
                d.month_bucket,
                need_cnt,
                d.used_enum_mask,
            )
            .is_err()
        {
            return false;
        }
    }

    let ng = collector.groups.len();
    for (idx, g) in collector.groups.iter().enumerate() {
        let mut cg = TwoEmitGroupC {
            neids: 0,
            period_row: g.period_row,
            month_bucket: g.month_bucket,
            dim_keys: g.dim_keys,
            cnt: g.cnt,
            avg_leaf: SiftScopeLeafAggC {
                sum_f: g.avg_sum_f,
                ..SiftScopeLeafAggC::default()
            },
            cnt_leaf: SiftScopeLeafAggC {
                sum: i128_to_ci128(g.cnt_sum),
                ..SiftScopeLeafAggC::default()
            },
            enum_leaf: [SiftScopeLeafAggC::default(); SIFT_SCOPE_LIST_ENUM_MAX],
            has_bins: g.has_bins,
            avg_bins: SiftScopeGroupBinsC { bin_n: g.bin_n },
            has_minmax: g.has_minmax,
            min_bits: g.min_bits,
            max_bits: g.max_bits,
        };
        for e in 0..SIFT_SCOPE_LIST_ENUM_MAX {
            cg.enum_leaf[e].sum = i128_to_ci128(g.enum_sums[e]);
        }
        // SAFETY: caller allocated `out_groups` with at least `dim.ngroups >= ng` entries.
        unsafe {
            out_groups.add(idx).write(cg);
        }
    }
    // SAFETY: `ngroups_out` is a valid writable pointer.
    unsafe {
        *ngroups_out = ng as u32;
    }
    if !handle_out.is_null() {
        let boxed = Box::new(TwoScopeCollectorHandle { collector });
        // SAFETY: `handle_out` is a valid writable pointer.
        unsafe {
            *handle_out = Box::into_raw(boxed).cast();
        }
    }
    true
}

/// Probes entity-month cube dim groups against `handle`, writing matched group indices
/// (deduped for `ei_plus_1`) into `out_matched_idx` (capacity >= `sd.ngroups`).
/// Returns `false` if an inexact filter match occurs.
///
/// # Safety
/// All pointers must be valid for their declared lengths.
pub unsafe extern "C" fn sift_rs_two_scope_ent_month_match(
    handle: *mut c_void,
    ec: *const SiftScopeCubeAccC,
    esd: *const SiftScopeDimC,
    enk: u32,
    edim_slot: *const i32,
    avg_slot: i32,
    filters: *const TwoScopeDimFilterC,
    nfilters: i32,
    ei_plus_1: u32,
    out_matched_idx: *mut u32,
    nmatched_out: *mut u32,
) -> bool {
    if handle.is_null()
        || ec.is_null()
        || esd.is_null()
        || edim_slot.is_null()
        || out_matched_idx.is_null()
        || nmatched_out.is_null()
    {
        return false;
    }
    // SAFETY: `handle` was returned by `sift_rs_two_scope_collect_dim_groups`.
    let st = unsafe { &mut *handle.cast::<TwoScopeCollectorHandle>() };
    // SAFETY: caller guarantees valid `ec`, `esd`, and `edim_slot`.
    let c = unsafe { &*ec };
    // SAFETY: caller guarantees valid `esd`.
    let dim = unsafe { &*esd };
    let mut dslot = [-1i32; SIFT_SCOPE_DIMS_CAP];
    // SAFETY: `edim_slot` has `SIFT_SCOPE_DIMS_CAP` entries.
    dslot.copy_from_slice(unsafe { slice::from_raw_parts(edim_slot, SIFT_SCOPE_DIMS_CAP) });
    if avg_slot < 0 || (avg_slot as u32) >= u32::from(c.shape.nmeas) {
        return false;
    }
    let (gm_off, _ge_off, _gb_off, rec_size) = shape_rec_layout(&c.shape, enk);
    // SAFETY: caller guarantees valid filters.
    let flts = unsafe { convert_filters(filters, nfilters) };
    let mut nmatched = 0usize;

    for i in 0..(dim.ngroups as usize) {
        // SAFETY: `dim.groups` has `dim.ngroups` records of `rec_size` bytes.
        let rec_ptr = unsafe { dim.groups.cast::<u8>().add(i * rec_size) };
        // SAFETY: first `enk` i64s are keys.
        let keys = unsafe { slice::from_raw_parts(rec_ptr.cast::<i64>(), enk as usize) };
        // SAFETY: `u64` count follows keys.
        let cnt = unsafe { *rec_ptr.add((enk as usize) * size_of::<i64>()).cast::<u64>() };
        // SAFETY: `gm` array starts at `gm_off`.
        let gm = unsafe {
            slice::from_raw_parts(
                rec_ptr.add(gm_off).cast::<SiftScopeGroupMC>(),
                usize::from(c.shape.nmeas),
            )
        };
        if cnt == 0 || gm[avg_slot as usize].nn == 0 {
            continue;
        }
        match st
            .collector
            .probe_entity_group(keys, &dslot, &flts, ei_plus_1)
        {
            Ok(Some(bi)) => {
                // SAFETY: `out_matched_idx` has at least `dim.ngroups` slots.
                unsafe {
                    *out_matched_idx.add(nmatched) = bi as u32;
                }
                nmatched += 1;
            }
            Ok(None) => {}
            Err(_) => return false,
        }
    }
    // SAFETY: `nmatched_out` is writable.
    unsafe {
        *nmatched_out = nmatched as u32;
    }
    true
}

/// Drops a `TwoScopeCollectorHandle`.
///
/// # Safety
/// `ptr` must be null or a pointer returned by `sift_rs_two_scope_collect_dim_groups`.
pub unsafe extern "C" fn sift_rs_two_scope_collector_drop(ptr: *mut c_void) {
    if !ptr.is_null() {
        // SAFETY: `ptr` came from `Box::into_raw`.
        drop(unsafe { Box::from_raw(ptr.cast::<TwoScopeCollectorHandle>()) });
    }
}

/// Computes `AggAccC[naggs]` from `TwoEmitGroupC` (`build_group_acc`).
///
/// # Safety
/// `plans` and `acc_out` must hold `naggs` elements; `g` must be valid.
pub unsafe extern "C" fn sift_rs_two_scope_build_group_acc(
    plans: *const TwoScopeAccPlanC,
    naggs: i32,
    g: *const TwoEmitGroupC,
    acc_out: *mut AggAccC,
) {
    if plans.is_null() || g.is_null() || acc_out.is_null() || naggs <= 0 {
        return;
    }
    // SAFETY: caller guarantees `g` is valid.
    let grp = unsafe { &*g };
    // SAFETY: caller guarantees `plans` has `naggs` elements.
    let pl = unsafe { slice::from_raw_parts(plans, naggs as usize) };
    // SAFETY: caller guarantees `acc_out` has `naggs` writable elements.
    let out = unsafe { slice::from_raw_parts_mut(acc_out, naggs as usize) };
    let mut enum_sums = [0i128; SIFT_SCOPE_LIST_ENUM_MAX];
    for (e, dst) in enum_sums.iter_mut().enumerate() {
        *dst = ci128_to_i128(grp.enum_leaf[e].sum);
    }
    for j in 0..(naggs as usize) {
        out[j] = build_one_group_acc(
            pl[j],
            grp.cnt,
            grp.avg_leaf.sum_f,
            ci128_to_i128(grp.cnt_leaf.sum),
            &enum_sums,
            &grp.avg_bins.bin_n,
            grp.min_bits,
            grp.max_bits,
        );
    }
}

/// Replicates row 0 of `CSiftVec` across `0..n` (`replicate_key_row0`).
///
/// # Safety
/// `v` must be a valid `CSiftVec` with `data` and `valid` sized for at least `n` rows.
pub unsafe extern "C" fn sift_rs_two_scope_replicate_key_row0(v: *mut CSiftVec, n: u32) {
    if v.is_null() || n == 0 {
        return;
    }
    // SAFETY: caller guarantees `v` is valid.
    let vec = unsafe { &mut *v };
    let nwords = (n as usize).div_ceil(64);
    if vec.valid.is_null() {
        return;
    }
    // SAFETY: caller guarantees `valid` has `nwords` words.
    let valid = unsafe { slice::from_raw_parts_mut(vec.valid, nwords) };
    if (valid[0] & 1) == 0 {
        valid.fill(0);
        return;
    }
    for (w, slot) in valid.iter_mut().enumerate() {
        *slot = if w + 1 < nwords || (n & 63) == 0 {
            !0u64
        } else {
            (1u64 << (n & 63)) - 1
        };
    }
    if vec.data.is_null() || n <= 1 {
        return;
    }
    let count = n as usize;
    // SAFETY: `data` holds `count` elements of the variant's type.
    unsafe {
        match vec.r#type {
            SVEC_I32 => splat_first::<i32>(vec.data, count),
            SVEC_BOOL => splat_first::<u8>(vec.data, count),
            SVEC_F64 => splat_first::<f64>(vec.data, count),
            SVEC_STRVIEW => splat_first::<[u64; 2]>(vec.data, count),
            SVEC_DATUM => splat_first::<usize>(vec.data, count),
            _ => splat_first::<i64>(vec.data, count),
        }
    }
}

#[inline]
unsafe fn splat_first<T: Copy>(data: *mut c_void, count: usize) {
    // SAFETY: caller guarantees `data` holds `count >= 1` writable `T` elements.
    let sl = unsafe { slice::from_raw_parts_mut(data.cast::<T>(), count) };
    let v0 = sl[0];
    sl[1..].fill(v0);
}

/// Checks that all required list-measure slots in `cube` are present and not skipped.
///
/// # Safety
/// `cube` and `desc` must be valid pointers.
pub unsafe extern "C" fn sift_rs_two_scope_cube_slots_exact(
    cube: *const SiftScopeCubeAccC,
    desc: *const TwoScopeCollectDescC,
) -> bool {
    if cube.is_null() || desc.is_null() {
        return false;
    }
    // SAFETY: caller guarantees valid `cube` and `desc`.
    let c = unsafe { &*cube };
    // SAFETY: caller guarantees valid `desc`.
    let d = unsafe { &*desc };
    let nmeas = u32::from(c.shape.nmeas);
    if c.leaf.is_null() || d.avg_slot < 0 || (d.avg_slot as u32) >= nmeas {
        return false;
    }
    // SAFETY: `c.leaf` holds `nmeas` valid `SiftScopeLeafAggC` entries.
    let leaves = unsafe { slice::from_raw_parts(c.leaf, nmeas as usize) };
    use sift_f2_cube::shape::SIFT_SLA_SKIP;
    if (leaves[d.avg_slot as usize].zflags & SIFT_SLA_SKIP) != 0 {
        return false;
    }
    if d.cnt_slot >= 0
        && ((d.list_need_mask >> (d.cnt_slot as u32)) & 1) != 0
        && ((d.cnt_slot as u32) >= nmeas
            || (leaves[d.cnt_slot as usize].zflags & SIFT_SLA_SKIP) != 0)
    {
        return false;
    }
    let nenums = d.nenums.clamp(0, SIFT_SCOPE_LIST_ENUM_MAX as i32) as usize;
    for e in 0..nenums {
        if ((d.used_enum_mask >> e) & 1) != 0 {
            let es = d.enum_slots[e];
            if es < 0 || (es as u32) >= nmeas || (leaves[es as usize].zflags & SIFT_SLA_SKIP) != 0 {
                return false;
            }
        }
    }
    true
}

/// Builds a flat `TwoEmitGroupC` from `cube` (`collect_flat_group`).
/// Returns:
/// - `0`: empty (`nn == 0`), nothing to emit
/// - `1`: built `out_group`, no dset needed
/// - `2`: built `out_group`, use `dset[0]`
/// - `3`: built `out_group`, use `dset[1]`
/// - `4`: built `out_group`, needs entity-month fallback
/// - `-1`: refused / inexact
///
/// # Safety
/// `cube`, `desc`, and `out_group` must be valid pointers.
pub unsafe extern "C" fn sift_rs_two_scope_build_flat_group(
    cube: *const SiftScopeCubeAccC,
    desc: *const TwoScopeCollectDescC,
    need_dist_ent: bool,
    dset_filter_meas: i32,
    out_group: *mut TwoEmitGroupC,
) -> i32 {
    if cube.is_null() || desc.is_null() || out_group.is_null() {
        return -1;
    }
    // SAFETY: caller guarantees valid `cube` and `desc`.
    let c = unsafe { &*cube };
    // SAFETY: caller guarantees valid `desc`.
    let d = unsafe { &*desc };
    let nmeas = u32::from(c.shape.nmeas);
    if c.leaf.is_null() || d.avg_slot < 0 || (d.avg_slot as u32) >= nmeas {
        return -1;
    }
    // SAFETY: `c.leaf` holds `nmeas` valid entries.
    let leaves = unsafe { slice::from_raw_parts(c.leaf, nmeas as usize) };
    let avg_leaf = leaves[d.avg_slot as usize];
    let nn = c.row_count.saturating_sub(avg_leaf.nnull);
    if nn == 0 {
        return 0;
    }
    use sift_f2_cube::shape::SIFT_SLA_BINS;
    if d.need_bins
        && (!shape_bin_test(&c.shape, d.avg_slot as u32) || (avg_leaf.zflags & SIFT_SLA_BINS) == 0)
    {
        return -1;
    }
    let mut g = TwoEmitGroupC {
        neids: 0,
        period_row: d.period_row,
        month_bucket: d.month_bucket,
        dim_keys: [0; SIFT_SCOPE_DIMS_CAP],
        cnt: nn,
        avg_leaf,
        cnt_leaf: SiftScopeLeafAggC::default(),
        enum_leaf: [SiftScopeLeafAggC::default(); SIFT_SCOPE_LIST_ENUM_MAX],
        has_bins: d.need_bins,
        avg_bins: SiftScopeGroupBinsC {
            bin_n: if d.need_bins { avg_leaf.bin_n } else { [0; 5] },
        },
        has_minmax: d.need_minmax,
        min_bits: if d.need_minmax { avg_leaf.min } else { 0 },
        max_bits: if d.need_minmax { avg_leaf.max } else { 0 },
    };
    if d.cnt_slot >= 0
        && (d.cnt_slot as u32) < nmeas
        && ((d.list_need_mask >> (d.cnt_slot as u32)) & 1) != 0
    {
        g.cnt_leaf = leaves[d.cnt_slot as usize];
    }
    let nenums = d.nenums.clamp(0, SIFT_SCOPE_LIST_ENUM_MAX as i32) as usize;
    for e in 0..nenums {
        if ((d.used_enum_mask >> e) & 1) != 0 {
            let es = d.enum_slots[e] as usize;
            g.enum_leaf[e] = leaves[es];
        }
    }
    // SAFETY: caller guarantees `out_group` is writable.
    unsafe {
        out_group.write(g);
    }
    if !need_dist_ent {
        return 1;
    }
    // SAFETY: `c.dset[0..2]` are null or point to valid `SiftScopeDSetC`.
    let d0_ok = c.shape.ndsets >= 1 && (c.dset[0].is_null() || unsafe { !(*c.dset[0]).overflow });
    if avg_leaf.nnull == 0 && d0_ok {
        return 2;
    }
    // SAFETY: `c.dset[1]` is null or valid when `ndsets >= 2`.
    let d1_ok = c.shape.ndsets >= 2
        && dset_filter_meas == d.avg_slot
        && (c.dset[1].is_null() || unsafe { !(*c.dset[1]).overflow });
    if d1_ok {
        return 3;
    }
    4
}

/// Validates whether a `SiftColOp` is supported for a DICT or INT scope dim filter.
pub extern "C" fn sift_rs_two_scope_dim_op_ok(op: u32, is_dict: bool, text_bytes_eq: bool) -> bool {
    use sift_f2_agg::two_scope::{
        COLOP_EQ, COLOP_GE, COLOP_GT, COLOP_IN, COLOP_ISNULL, COLOP_LE, COLOP_LT, COLOP_NOTNULL,
    };
    if is_dict {
        match op {
            COLOP_EQ | COLOP_IN => text_bytes_eq,
            COLOP_ISNULL | COLOP_NOTNULL => true,
            _ => false,
        }
    } else {
        matches!(
            op,
            COLOP_EQ
                | COLOP_IN
                | COLOP_ISNULL
                | COLOP_NOTNULL
                | COLOP_LT
                | COLOP_LE
                | COLOP_GT
                | COLOP_GE
        )
    }
}
