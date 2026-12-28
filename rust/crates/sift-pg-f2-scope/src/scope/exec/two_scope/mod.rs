use sift_f2_agg::two_scope::exec::AddRecordArgs;
pub mod exec_bind;
pub mod exec_collect;
pub mod exec_emit;
pub mod exec_plan;
use crate::guard::opt_slice;
use crate::shared::{
    CSiftVec, SiftCI128A8, SiftScopeCubeAccC, SiftScopeDimC, SiftScopeGroupBinsC,
    SiftScopeGroupExtC, SiftScopeGroupMC, SiftScopeLeafAggC, SiftScopeShapeC,
};
use core::ffi::c_void;
use core::mem::size_of;
use core::slice;
use sift_abi::agg::{SVEC_BOOL, SVEC_DATUM, SVEC_F64, SVEC_I32, SVEC_STRVIEW};
use sift_f2_agg::two_scope::{
    AggAccC, BuildOneGroupAccArgs, DaySpan, DimGroupRecord, DimSetSpec, SIFT_SCOPE_LIST_ENUM_MAX,
    ScopeMonthWindowC, TwoScopeAccPlanC, TwoScopeDimCollector, TwoScopeDimFilter,
    build_one_group_acc, intersect_day_spans, merge_day_spans, window_from_days,
};
use sift_f2_cube::shape::SIFT_SCOPE_DIMS_CAP;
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
sift_pg_base::from_zeros!(TwoEmitGroupC);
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
    let (bit, mut pop) = (slot & 63, 0usize);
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
    unsafe {
        if raw.is_null() || n <= 0 {
            return Vec::new();
        }
        let slice_in = slice::from_raw_parts(raw, n as usize);
        let mut out = Vec::with_capacity(slice_in.len());
        for f in slice_in {
            let vals = opt_slice(f.set_vals, f.set_n as usize);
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
}
pub fn sift_rs_two_scope_merge_day_spans(sp: &mut [DaySpan], n: i32) -> i32 {
    if sp.is_empty() || n <= 0 {
        return 0;
    }
    let s = sp;
    merge_day_spans(s) as i32
}
pub unsafe fn sift_rs_two_scope_intersect_day_spans(
    a: &[DaySpan],
    na: i32,
    b: &[DaySpan],
    nb: i32,
    out: *mut DaySpan,
    max_out: i32,
) -> i32 {
    unsafe {
        if na <= 0 || nb <= 0 || a.is_empty() || b.is_empty() {
            return 0;
        }
        if out.is_null() || max_out <= 0 {
            return -1;
        }
        let (sa, sb) = (a, b);
        let Some(res) = intersect_day_spans(sa, sb, max_out as usize) else {
            return -1;
        };
        sift_pg_base::guard::write_slice(out, res.as_ref());
        res.len() as i32
    }
}
pub unsafe fn sift_rs_two_scope_window_from_days(
    s: &DaySpan,
    unit: i64,
    out: *mut ScopeMonthWindowC,
) {
    if out.is_null() {
        return;
    }
    unsafe { *out = window_from_days(*s, unit) };
}
#[derive(Debug)]
pub struct SiftRsTwoScopeCollectDimGroupsArgs<'a0, 'a1> {
    pub cube: *const SiftScopeCubeAccC,
    pub sd: *const SiftScopeDimC,
    pub nk: u32,
    pub dim_slot: *const i32,
    pub d: &'a0 TwoScopeCollectDescC,
    pub filters: *const TwoScopeDimFilterC,
    pub nfilters: i32,
    pub out_groups: *mut TwoEmitGroupC,
    pub ngroups_out: &'a1 mut u32,
    pub handle_out: *mut *mut c_void,
}
pub unsafe fn sift_rs_two_scope_collect_dim_groups(
    SiftRsTwoScopeCollectDimGroupsArgs {
        cube,
        sd,
        nk,
        dim_slot,
        d,
        filters,
        nfilters,
        out_groups,
        ngroups_out,
        handle_out,
    }: SiftRsTwoScopeCollectDimGroupsArgs<'_, '_>,
) -> bool {
    unsafe {
        if cube.is_null() || sd.is_null() || dim_slot.is_null() || out_groups.is_null() {
            return false;
        }
        let (c, dim) = (&*cube, &*sd);
        let mut dslot = [-1i32; SIFT_SCOPE_DIMS_CAP];
        let dslot_in = slice::from_raw_parts(dim_slot, SIFT_SCOPE_DIMS_CAP);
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
        let flts = convert_filters(filters, nfilters);
        let mut collector = TwoScopeDimCollector::new(d.out_dim_mask, dim.ngroups as usize);
        let need_cnt = d.cnt_slot >= 0
            && (d.cnt_slot as u32) < u32::from(c.shape.nmeas)
            && ((d.list_need_mask >> (d.cnt_slot as u32)) & 1) != 0;
        for i in 0..(dim.ngroups as usize) {
            let rec_ptr = dim.groups.cast::<u8>().add(i * rec_size);
            let keys = slice::from_raw_parts(rec_ptr.cast::<i64>(), nk as usize);
            let cnt = *rec_ptr.add((nk as usize) * size_of::<i64>()).cast::<u64>();
            let gm = slice::from_raw_parts(
                rec_ptr.add(gm_off).cast::<SiftScopeGroupMC>(),
                usize::from(c.shape.nmeas),
            );
            let avg_m = &gm[avg_slot];
            let avg_sum_f = avg_m.val.sum_f;
            let cnt_sum = if need_cnt {
                ci128_to_i128(gm[d.cnt_slot as usize].val.sum)
            } else {
                0
            };
            let mut enum_sums = [0i128; SIFT_SCOPE_LIST_ENUM_MAX];
            let nenums = d.nenums.clamp(0, SIFT_SCOPE_LIST_ENUM_MAX as i32) as usize;
            for (e, dst) in enum_sums.iter_mut().enumerate().take(nenums) {
                if ((d.used_enum_mask >> e) & 1) != 0 {
                    let es = d.enum_slots[e] as usize;
                    *dst = ci128_to_i128(gm[es].val.sum);
                }
            }
            let bins = if d.need_bins {
                let gb = &*rec_ptr
                    .add(gb_off)
                    .cast::<SiftScopeGroupBinsC>()
                    .add(bin_ord);
                Some(gb.bin_n)
            } else {
                None
            };
            let minmax = if d.need_minmax && c.shape.minmax {
                let ge = &*rec_ptr
                    .add(ge_off)
                    .cast::<SiftScopeGroupExtC>()
                    .add(avg_slot);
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
                .add_record(AddRecordArgs {
                    rec: &rec,
                    dim_slot: &dslot,
                    str_out_dim_mask: d.str_out_dim_mask,
                    filters: &flts,
                    period_row: d.period_row,
                    month_bucket: d.month_bucket,
                    need_cnt,
                    used_enum_mask: d.used_enum_mask,
                })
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
            out_groups.add(idx).write(cg);
        }
        *ngroups_out = ng as u32;
        if !handle_out.is_null() {
            let boxed = Box::new(TwoScopeCollectorHandle { collector });
            *handle_out = Box::into_raw(boxed).cast();
        }
        true
    }
}
#[derive(Debug)]
pub struct SiftRsTwoScopeEntMonthMatchArgs<'a0, 'a1> {
    pub handle: *mut TwoScopeCollectorHandle,
    pub c: &'a0 SiftScopeCubeAccC,
    pub esd: *const SiftScopeDimC,
    pub enk: u32,
    pub edim_slot: *const i32,
    pub avg_slot: i32,
    pub filters: *const TwoScopeDimFilterC,
    pub nfilters: i32,
    pub ei_plus_1: u32,
    pub out_matched_idx: *mut u32,
    pub nmatched_out: &'a1 mut u32,
}
pub unsafe fn sift_rs_two_scope_ent_month_match(
    SiftRsTwoScopeEntMonthMatchArgs {
        handle,
        c,
        esd,
        enk,
        edim_slot,
        avg_slot,
        filters,
        nfilters,
        ei_plus_1,
        out_matched_idx,
        nmatched_out,
    }: SiftRsTwoScopeEntMonthMatchArgs<'_, '_>,
) -> bool {
    unsafe {
        if handle.is_null() || esd.is_null() || edim_slot.is_null() || out_matched_idx.is_null() {
            return false;
        }
        let (st, dim) = (&mut *handle, &*esd);
        let mut dslot = [-1i32; SIFT_SCOPE_DIMS_CAP];
        dslot.copy_from_slice(slice::from_raw_parts(edim_slot, SIFT_SCOPE_DIMS_CAP));
        if avg_slot < 0 || (avg_slot as u32) >= u32::from(c.shape.nmeas) {
            return false;
        }
        let (gm_off, _ge_off, _gb_off, rec_size) = shape_rec_layout(&c.shape, enk);
        let flts = convert_filters(filters, nfilters);
        let mut nmatched = 0usize;
        for i in 0..(dim.ngroups as usize) {
            let rec_ptr = dim.groups.cast::<u8>().add(i * rec_size);
            let keys = slice::from_raw_parts(rec_ptr.cast::<i64>(), enk as usize);
            let cnt = *rec_ptr.add((enk as usize) * size_of::<i64>()).cast::<u64>();
            let gm = slice::from_raw_parts(
                rec_ptr.add(gm_off).cast::<SiftScopeGroupMC>(),
                usize::from(c.shape.nmeas),
            );
            if cnt == 0 || gm[avg_slot as usize].nn == 0 {
                continue;
            }
            match st
                .collector
                .probe_entity_group(keys, &dslot, &flts, ei_plus_1)
            {
                Ok(Some(bi)) => {
                    *out_matched_idx.add(nmatched) = bi as u32;
                    nmatched += 1;
                }
                Ok(None) => {}
                Err(_) => return false,
            }
        }
        *nmatched_out = nmatched as u32;
        true
    }
}
pub unsafe fn sift_rs_two_scope_collector_drop(ptr: *mut TwoScopeCollectorHandle) {
    if !ptr.is_null() {
        drop(unsafe { Box::from_raw(ptr) });
    }
}
pub fn sift_rs_two_scope_build_group_acc(
    plans: &[TwoScopeAccPlanC],
    naggs: i32,
    g: &TwoEmitGroupC,
    acc_out: &mut [AggAccC],
) {
    if plans.is_empty() || acc_out.is_empty() || naggs <= 0 {
        return;
    }
    let (grp, pl, out) = (g, plans, acc_out);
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
            BuildOneGroupAccArgs::new(grp.min_bits, grp.max_bits),
        );
    }
}
pub unsafe fn sift_rs_two_scope_replicate_key_row0(vec: &mut CSiftVec, n: u32) {
    unsafe {
        if n == 0 {
            return;
        }
        let nwords = (n as usize).div_ceil(64);
        if vec.valid.is_null() {
            return;
        }
        let valid = slice::from_raw_parts_mut(vec.valid, nwords);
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
        {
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
}
#[inline]
unsafe fn splat_first<T: Copy>(data: *mut c_void, count: usize) {
    let sl = unsafe { slice::from_raw_parts_mut(data.cast::<T>(), count) };
    let v0 = sl[0];
    sl[1..].fill(v0);
}
pub unsafe fn sift_rs_two_scope_cube_slots_exact(
    c: &SiftScopeCubeAccC,
    d: &TwoScopeCollectDescC,
) -> bool {
    let nmeas = u32::from(c.shape.nmeas);
    if c.leaf.is_null() || d.avg_slot < 0 || (d.avg_slot as u32) >= nmeas {
        return false;
    }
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
pub unsafe fn sift_rs_two_scope_build_flat_group(
    cube: *const SiftScopeCubeAccC,
    d: &TwoScopeCollectDescC,
    need_dist_ent: bool,
    dset_filter_meas: i32,
    out_group: *mut TwoEmitGroupC,
) -> i32 {
    unsafe {
        if cube.is_null() || out_group.is_null() {
            return -1;
        }
        let c = &*cube;
        let nmeas = u32::from(c.shape.nmeas);
        if c.leaf.is_null() || d.avg_slot < 0 || (d.avg_slot as u32) >= nmeas {
            return -1;
        }
        let leaves = slice::from_raw_parts(c.leaf, nmeas as usize);
        let avg_leaf = leaves[d.avg_slot as usize];
        let nn = c.row_count.saturating_sub(avg_leaf.nnull);
        if nn == 0 {
            return 0;
        }
        use sift_f2_cube::shape::SIFT_SLA_BINS;
        if d.need_bins
            && (!shape_bin_test(&c.shape, d.avg_slot as u32)
                || (avg_leaf.zflags & SIFT_SLA_BINS) == 0)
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
        out_group.write(g);
        if !need_dist_ent {
            return 1;
        }
        let d0_ok = c.shape.ndsets >= 1 && (c.dset[0].is_null() || !(*c.dset[0]).overflow);
        if avg_leaf.nnull == 0 && d0_ok {
            return 2;
        }
        let d1_ok = c.shape.ndsets >= 2
            && dset_filter_meas == d.avg_slot
            && (c.dset[1].is_null() || !(*c.dset[1]).overflow);
        if d1_ok {
            return 3;
        }
        4
    }
}
pub fn sift_rs_two_scope_dim_op_ok(op: u32, is_dict: bool, text_bytes_eq: bool) -> bool {
    use sift_f2_agg::two_scope::{
        COL_CMP_EQ, COL_CMP_GE, COL_CMP_GT, COL_CMP_IN, COL_CMP_ISNULL, COL_CMP_LE, COL_CMP_LT,
        COL_CMP_NOTNULL,
    };
    if is_dict {
        match op {
            COL_CMP_EQ | COL_CMP_IN => text_bytes_eq,
            COL_CMP_ISNULL | COL_CMP_NOTNULL => true,
            _ => false,
        }
    } else {
        matches!(
            op,
            COL_CMP_EQ
                | COL_CMP_IN
                | COL_CMP_ISNULL
                | COL_CMP_NOTNULL
                | COL_CMP_LT
                | COL_CMP_LE
                | COL_CMP_GT
                | COL_CMP_GE
        )
    }
}
