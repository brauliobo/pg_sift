use sift_f2_agg::two_scope::exec::AddRecordArgs;
pub mod exec_bind;
pub mod exec_collect;
pub mod exec_emit;
pub mod exec_plan;
use crate::guard::opt_slice;
use crate::shared::{
    CSiftVec, SiftCI128A8, SiftScopeCubeAccC, SiftScopeDimC, SiftScopeGroupBinsC, SiftScopeGroupExtC, SiftScopeGroupMC,
    SiftScopeLeafAggC, SiftScopeShapeC,
};
use core::mem::size_of;
use sift_abi::agg::{SVEC_BOOL, SVEC_DATUM, SVEC_F64, SVEC_I32, SVEC_STRVIEW};
use sift_f2_agg::two_scope::{DimGroupRecord, SIFT_SCOPE_LIST_ENUM_MAX, TwoScopeDimCollector, TwoScopeDimFilter};
use sift_f2_cube::shape::{SIFT_SCOPE_DIMS_CAP, SIFT_SLA_BINS, SIFT_SLA_SKIP};
#[inline]
const fn ci128_to_i128(x: SiftCI128A8) -> i128 {
    ((x.hi as u128) << 64 | (x.lo as u128)) as i128
}
#[inline]
const fn i128_to_ci128(v: i128) -> SiftCI128A8 {
    SiftCI128A8 { lo: v as u64, hi: ((v as u128) >> 64) as u64 }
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
/// Which measures of a cube a query reads, and the period that its rows belong to.
#[derive(Copy, Clone, Debug)]
pub(crate) struct CollectDesc {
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
impl CollectDesc {
    fn needs_count(&self) -> bool {
        self.cnt_slot >= 0 && (self.list_need_mask >> self.cnt_slot) & 1 != 0
    }

    /// The enum values that the query reads, each with its measure.
    fn enums(&self) -> impl Iterator<Item = (usize, usize)> {
        let slots = self.enum_slots.iter().take(self.nenums.max(0) as usize).enumerate();
        slots.filter(|(e, _)| (self.used_enum_mask >> e) & 1 != 0).map(|(e, &slot)| (e, slot as usize))
    }
}

/// The measures of a cube that its shape counts; empty when it has none.
///
/// # Safety
/// `cube` is initialized.
pub(crate) unsafe fn leaves_of(cube: &SiftScopeCubeAccC) -> &[SiftScopeLeafAggC] {
    // SAFETY: the caller promises that the measures are null or as many as the shape says.
    unsafe { opt_slice(cube.leaf, usize::from(cube.shape.nmeas)) }
}

/// One group of a dimension.
struct GroupRecord<'a> {
    keys: &'a [i64],
    cnt: u64,
    measures: &'a [SiftScopeGroupMC],
    extrema: &'a [SiftScopeGroupExtC],
    bins: &'a [SiftScopeGroupBinsC],
}

/// The groups of a dimension of `cube`, which are keyed by `nk` values.
///
/// # Safety
/// `cube` is initialized, and `dim` is one of its dimensions with `nk` key columns.
unsafe fn group_records<'a>(
    cube: &'a SiftScopeCubeAccC,
    dim: &'a SiftScopeDimC,
    nk: u32,
) -> impl Iterator<Item = GroupRecord<'a>> {
    let (nk, nmeas, shape) = (nk as usize, usize::from(cube.shape.nmeas), &cube.shape);
    let nbins = if shape.dim_bins { shape.bin_meas.w.iter().map(|w| w.count_ones() as usize).sum() } else { 0 };
    let next = if shape.minmax { nmeas } else { 0 };
    let measures_at = (nk + 1) * size_of::<i64>();
    let extrema_at = measures_at + nmeas * size_of::<SiftScopeGroupMC>();
    let bins_at = extrema_at + next * size_of::<SiftScopeGroupExtC>();
    let bytes = bins_at + nbins * size_of::<SiftScopeGroupBinsC>();
    (0..dim.ngroups as usize).map(move |i| {
        // SAFETY: the groups lie one after the other in the layout of the shape, as the offsets above follow it.
        unsafe {
            let at = dim.groups.cast::<u8>().cast_const().add(i * bytes);
            GroupRecord {
                keys: opt_slice(at.cast(), nk),
                cnt: at.add(nk * size_of::<i64>()).cast::<u64>().read_unaligned(),
                measures: opt_slice(at.add(measures_at).cast(), nmeas),
                extrema: opt_slice(at.add(extrema_at).cast(), next),
                bins: opt_slice(at.add(bins_at).cast(), nbins),
            }
        }
    })
}

/// Groups the records of a dimension by the keys that the query returns; `None` when the cube cannot answer.
///
/// # Safety
/// As for [`group_records`].
pub(crate) unsafe fn collect_groups(
    cube: &SiftScopeCubeAccC,
    dim: &SiftScopeDimC,
    nk: u32,
    dim_slot: &[i32; SIFT_SCOPE_DIMS_CAP],
    d: &CollectDesc,
    filters: &[TwoScopeDimFilter<'_>],
) -> Option<(Vec<TwoEmitGroupC>, TwoScopeDimCollector)> {
    let shape = &cube.shape;
    let avg_slot = usize::try_from(d.avg_slot).ok().filter(|&s| s < usize::from(shape.nmeas))?;
    if d.need_bins && !(shape.dim_bins && shape_bin_test(shape, avg_slot as u32)) {
        return None;
    }
    let bin_ord = d.need_bins.then(|| shape_bin_ord(shape, avg_slot as u32));
    let need_cnt = d.needs_count() && (d.cnt_slot as u32) < u32::from(shape.nmeas);
    let mut collector = TwoScopeDimCollector::new(d.out_dim_mask, dim.ngroups as usize);
    // SAFETY: the caller's promise is passed on, and the sum of each measure is an integer except for the average.
    let (records, sum_of) = unsafe { (group_records(cube, dim, nk), |m: &SiftScopeGroupMC| ci128_to_i128(m.val.sum)) };
    for r in records {
        let avg = &r.measures[avg_slot];
        let mut enum_sums = [0i128; SIFT_SCOPE_LIST_ENUM_MAX];
        for (e, slot) in d.enums() {
            enum_sums[e] = sum_of(&r.measures[slot]);
        }
        let rec = DimGroupRecord {
            keys: r.keys,
            cnt: r.cnt,
            avg_nn: avg.nn,
            // SAFETY: the measure of an average is a sum of floats.
            avg_sum_f: unsafe { avg.val.sum_f },
            cnt_sum: if need_cnt { sum_of(&r.measures[d.cnt_slot as usize]) } else { 0 },
            enum_sums,
            bins: bin_ord.map(|b| r.bins[b].bin_n),
            minmax: r.extrema.get(avg_slot).filter(|_| d.need_minmax).map(|e| (e.min, e.max)),
        };
        let args = AddRecordArgs {
            rec: &rec,
            dim_slot,
            str_out_dim_mask: d.str_out_dim_mask,
            filters,
            period_row: d.period_row,
            month_bucket: d.month_bucket,
            need_cnt,
            used_enum_mask: d.used_enum_mask,
        };
        collector.add_record(args).ok()?;
    }
    let int_leaf = |sum| SiftScopeLeafAggC { sum: i128_to_ci128(sum), ..SiftScopeLeafAggC::default() };
    let groups = collector.groups.iter().map(|g| TwoEmitGroupC {
        neids: 0,
        period_row: g.period_row,
        month_bucket: g.month_bucket,
        dim_keys: g.dim_keys,
        cnt: g.cnt,
        avg_leaf: SiftScopeLeafAggC { sum_f: g.avg_sum_f, ..SiftScopeLeafAggC::default() },
        cnt_leaf: int_leaf(g.cnt_sum),
        enum_leaf: g.enum_sums.map(int_leaf),
        has_bins: g.has_bins,
        avg_bins: SiftScopeGroupBinsC { bin_n: g.bin_n },
        has_minmax: g.has_minmax,
        min_bits: g.min_bits,
        max_bits: g.max_bits,
    });
    Some((groups.collect(), collector))
}

/// The groups of `collector` that the member with the cube `cube` belongs to; `None` when the cube cannot answer.
///
/// # Safety
/// As for [`group_records`].
pub(crate) unsafe fn groups_of_member(
    collector: &mut TwoScopeDimCollector,
    cube: &SiftScopeCubeAccC,
    dim: &SiftScopeDimC,
    nk: u32,
    dim_slot: &[i32; SIFT_SCOPE_DIMS_CAP],
    avg_slot: u16,
    filters: &[TwoScopeDimFilter<'_>],
    member: u32,
) -> Option<Vec<usize>> {
    if avg_slot >= cube.shape.nmeas {
        return None;
    }
    let mut found = Vec::new();
    // SAFETY: the caller's promise is passed on.
    for r in unsafe { group_records(cube, dim, nk) } {
        if r.cnt > 0 && r.measures[usize::from(avg_slot)].nn > 0 {
            found.extend(collector.probe_entity_group(r.keys, dim_slot, filters, member).ok()?);
        }
    }
    Some(found)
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
pub unsafe fn sift_rs_two_scope_replicate_key_row0(vec: &mut CSiftVec, n: u32) {
    unsafe {
        if n == 0 {
            return;
        }
        let nwords = (n as usize).div_ceil(64);
        if vec.valid_mut_ptr().is_null() {
            return;
        }
        let valid = sift_pg_base::guard::opt_slice_mut(vec.valid_mut_ptr(), nwords);
        if (valid[0] & 1) == 0 {
            valid.fill(0);
            return;
        }
        for (w, slot) in valid.iter_mut().enumerate() {
            *slot = if w + 1 < nwords || (n & 63) == 0 { !0u64 } else { (1u64 << (n & 63)) - 1 };
        }
        if vec.data_mut_ptr().is_null() || n <= 1 {
            return;
        }
        let count = n as usize;
        {
            match vec.ty() {
                SVEC_I32 => splat_first::<i32>(vec.data_mut_ptr(), count),
                SVEC_BOOL => splat_first::<u8>(vec.data_mut_ptr(), count),
                SVEC_F64 => splat_first::<f64>(vec.data_mut_ptr(), count),
                SVEC_STRVIEW => splat_first::<[u64; 2]>(vec.data_mut_ptr(), count),
                SVEC_DATUM => splat_first::<usize>(vec.data_mut_ptr(), count),
                _ => splat_first::<i64>(vec.data_mut_ptr(), count),
            }
        }
    }
}
#[inline]
unsafe fn splat_first<T: Copy>(data: *mut u8, count: usize) {
    let sl = unsafe {
        {
            let ptr: *mut T = data.cast();
            sift_pg_base::guard::opt_slice_mut(ptr, count)
        }
    };
    let v0 = sl[0];
    sl[1..].fill(v0);
}
pub fn sift_rs_two_scope_dim_op_ok(op: u32, is_dict: bool, text_bytes_eq: bool) -> bool {
    use sift_f2_agg::two_scope::{
        COL_CMP_EQ, COL_CMP_GE, COL_CMP_GT, COL_CMP_IN, COL_CMP_ISNULL, COL_CMP_LE, COL_CMP_LT, COL_CMP_NOTNULL,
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
/// Whether every measure that the query reads is exact.
pub(crate) fn slots_are_exact(leaves: &[SiftScopeLeafAggC], d: &CollectDesc) -> bool {
    let exact = |slot: usize| leaves.get(slot).is_some_and(|l| l.zflags & SIFT_SLA_SKIP == 0);
    exact(d.avg_slot as usize)
        && (!d.needs_count() || exact(d.cnt_slot as usize))
        && d.enums().all(|(_, slot)| exact(slot))
}

/// The members that a group without dimensions counts.
pub(crate) enum FlatMembers {
    NotNeeded,
    /// The values of this set of the cube.
    Set(usize),
    /// Those that have a value, one cube for each member.
    Probe,
}

/// The whole cube as one group.
pub(crate) enum FlatGroup {
    Unanswered,
    Empty,
    Rows(TwoEmitGroupC, FlatMembers),
}

/// # Safety
/// `cube` is initialized.
pub(crate) unsafe fn flat_group(
    cube: &SiftScopeCubeAccC,
    d: &CollectDesc,
    need_members: bool,
    dset_filter_meas: i32,
) -> FlatGroup {
    // SAFETY: the caller's promise is passed on; the sets of an initialized cube are null or valid.
    let (leaves, overflows) =
        unsafe { (leaves_of(cube), [0, 1].map(|s| cube.dset[s].as_ref().is_some_and(|set| set.overflow))) };
    let Some(&avg_leaf) = leaves.get(d.avg_slot as usize) else { return FlatGroup::Unanswered };
    let cnt = cube.row_count.saturating_sub(avg_leaf.nnull);
    if cnt == 0 {
        return FlatGroup::Empty;
    }
    if d.need_bins && !(shape_bin_test(&cube.shape, d.avg_slot as u32) && avg_leaf.zflags & SIFT_SLA_BINS != 0) {
        return FlatGroup::Unanswered;
    }
    let mut enum_leaf = [SiftScopeLeafAggC::default(); SIFT_SCOPE_LIST_ENUM_MAX];
    for (e, slot) in d.enums() {
        enum_leaf[e] = leaves[slot];
    }
    let cnt_leaf = leaves.get(d.cnt_slot as usize).filter(|_| d.needs_count()).copied().unwrap_or_default();
    let group = TwoEmitGroupC {
        neids: 0,
        period_row: d.period_row,
        month_bucket: d.month_bucket,
        dim_keys: [0; SIFT_SCOPE_DIMS_CAP],
        cnt,
        avg_leaf,
        cnt_leaf,
        enum_leaf,
        has_bins: d.need_bins,
        avg_bins: SiftScopeGroupBinsC { bin_n: if d.need_bins { avg_leaf.bin_n } else { [0; 5] } },
        has_minmax: d.need_minmax,
        min_bits: if d.need_minmax { avg_leaf.min } else { 0 },
        max_bits: if d.need_minmax { avg_leaf.max } else { 0 },
    };
    let holds = |s: usize| usize::from(cube.shape.ndsets) > s && !overflows[s];
    let members = if !need_members {
        FlatMembers::NotNeeded
    } else if avg_leaf.nnull == 0 && holds(0) {
        FlatMembers::Set(0)
    } else if dset_filter_meas == d.avg_slot && holds(1) {
        FlatMembers::Set(1)
    } else {
        FlatMembers::Probe
    };
    FlatGroup::Rows(group, members)
}
