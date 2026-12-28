//! Safe Rust implementations of dimension eligibility/selection/planning,
//! slot header-batch/projection/single-day-preagg planning, and entity
//! stride/ring/cube/dead-row operations (`dims.c`, `slot.c`, `ent.c`).

use sift_f2_cube::SiftMeasMask;
use sift_f2_cube::shape::{day_time_ok, scope_day_of, scope_month_of};

use crate::ent_slot_alg::u16_in_sorted;
use crate::over_exec::scale_time;

pub const COLK_SCALAR: u8 = 1;
pub(crate) const COLK_GROUP: u8 = 2;
pub(crate) const COLS_INT: u8 = 1;
pub const COLS_STR: u8 = 4;
pub(crate) const COLT_BOOL: u8 = 1;
pub(crate) const COLT_INT2: u8 = 2;
pub(crate) const COLT_INT8: u8 = 4;
pub const COLT_TEXT: u8 = 8;
pub(crate) const COLD_LOSSY: u32 = 0x0001;
pub(crate) const COLD_SCOPE: u32 = 0x0040;
pub(crate) const COLD_DERIVED: u32 = 0x0020 | 0x0040;
pub use sift_abi::format::SIFT_ZONE_NONE;
pub(crate) const SIFT_TSTRIDE_ROWS: usize = 256;
pub(crate) const SIFT_SCOPE_NO_MONTH: i32 = i32::MIN;

/// Per-column schema summary for dimension eligibility checks (`dims.c`).
#[derive(Copy, Clone, Debug, Default)]
pub struct DimColMeta {
    pub parent: i32,
    pub parent_kind: u8,
    pub kind: u8,
    pub store: u8,
    pub col_type: u8,
    pub flags: u32,
    pub lanes: u16,
    pub lane: u16,
    pub is_present: bool,
    pub is_map_key: bool,
    pub has_path: bool,
    pub is_jkey: bool,
    pub is_key_order: bool,
    pub kept: bool,
    pub plain_leaf: bool,
    pub inexact: bool,
    pub present: bool,
    pub absent: bool,
}

#[inline]
pub(crate) const fn is_int_dim(c: &DimColMeta) -> bool {
    c.plain_leaf && c.store == COLS_INT && c.col_type >= COLT_INT2 && c.col_type <= COLT_INT8
}

#[inline]
pub(crate) const fn is_text_dim(c: &DimColMeta) -> bool {
    c.parent < 0 && c.kind == COLK_SCALAR && c.store == COLS_STR && c.col_type == COLT_TEXT
}

#[inline]
pub(crate) const fn is_key_dim(c: &DimColMeta) -> bool {
    c.parent < 0 && c.kind == COLK_SCALAR && c.has_path && c.is_jkey
}

#[inline]
pub(crate) const fn dim_col_eligible(c: &DimColMeta) -> bool {
    c.kept
        && (c.flags & (COLD_DERIVED | COLD_SCOPE | COLD_LOSSY)) == 0
        && c.lanes <= 1
        && c.lane == 0
        && !c.is_present
}

/// Mirrors `sift_f2s_dim_zones` in `dims.c`.
#[inline]
pub fn dim_needs_zones(
    c: &DimColMeta,
    leaf: i32,
    member_leaf: i32,
    time_leaf: i32,
    explicit_dims: bool,
    in_explicit: bool,
) -> bool {
    if !dim_col_eligible(c) {
        return false;
    }
    if explicit_dims {
        return is_int_dim(c) && in_explicit;
    }
    leaf != member_leaf && leaf != time_leaf && !c.is_key_order && (is_int_dim(c) || is_key_dim(c))
}

/// Mirrors `sift_f2s_dim_reads` in `dims.c`.
#[inline]
pub const fn dim_reads_leaf(c: &DimColMeta, has_key_leaf_array: bool) -> bool {
    if !c.kept
        || (c.flags & (COLD_DERIVED | COLD_SCOPE | COLD_LOSSY)) != 0
        || c.lanes > 1
        || c.lane != 0
    {
        return false;
    }
    if c.is_present {
        return has_key_leaf_array;
    }
    if c.plain_leaf
        && (c.col_type == COLT_BOOL
            || c.col_type == COLT_TEXT
            || (c.store == COLS_INT && c.col_type >= COLT_INT2 && c.col_type <= COLT_INT8))
    {
        return true;
    }
    if c.parent < 0 && c.kind == COLK_SCALAR && c.has_path && (c.store == COLS_STR || c.is_jkey) {
        return true;
    }
    c.kind == COLK_GROUP
        || (c.parent >= 0
            && c.parent_kind == COLK_GROUP
            && c.kind == COLK_SCALAR
            && c.store == COLS_STR
            && c.col_type == COLT_TEXT)
}

/// Validates an explicit `dims = '...'` column list (`sift_f2s_dims_infer` upfront check).
pub fn validate_explicit_dim_list(cols: &[DimColMeta], explicit_leaves: &[i32]) -> bool {
    for &leaf in explicit_leaves {
        let Some(c) = usize::try_from(leaf).ok().and_then(|i| cols.get(i)) else {
            return false;
        };
        if !dim_col_eligible(c) {
            return false;
        }
        let ok = (c.plain_leaf && c.col_type == COLT_BOOL)
            || is_int_dim(c)
            || is_text_dim(c)
            || is_key_dim(c);
        if !ok {
            return false;
        }
    }
    true
}

/// Action returned by [`classify_dim_candidate`] for one column during `sift_f2s_dims_infer`.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum DimInferAction {
    Skip,
    EmitBoolInt,
    SampleInt,
    CollectText {
        exact: bool,
        sel_kex: bool,
        is_jkey: bool,
    },
    EmitKeyExists,
    CollectArrFlags,
}

/// Classifies column `i` during `sift_f2s_dims_infer` (`dims.c`).
pub fn classify_dim_candidate(
    cols: &[DimColMeta],
    leaf: usize,
    explicit_dims: bool,
    is_table: bool,
    member_leaf: i32,
    time_leaf: i32,
    dual_excl_leaf: i32,
) -> DimInferAction {
    let Some(c) = cols.get(leaf) else {
        return DimInferAction::Skip;
    };
    let leaf_i = leaf as i32;
    let is_jkey = !explicit_dims && is_key_dim(c);
    if (!explicit_dims
        && (leaf_i == member_leaf
            || leaf_i == time_leaf
            || (dual_excl_leaf >= 0 && leaf_i == dual_excl_leaf)
            || c.is_key_order))
        || !dim_col_eligible(c)
    {
        return DimInferAction::Skip;
    }
    if c.plain_leaf && c.col_type == COLT_BOOL && (!is_table || !c.inexact) {
        return DimInferAction::EmitBoolInt;
    }
    if is_int_dim(c) && (!is_table || !c.inexact) {
        return DimInferAction::SampleInt;
    }
    if is_text_dim(c) {
        let exact = if c.plain_leaf {
            !is_table || !c.inexact
        } else {
            !c.inexact
        };
        let sel_kex = is_jkey && c.present && c.absent;
        return DimInferAction::CollectText {
            exact,
            sel_kex,
            is_jkey,
        };
    }
    if is_jkey && c.present && c.absent {
        return DimInferAction::EmitKeyExists;
    }
    if c.parent >= 0
        && c.parent_kind == COLK_GROUP
        && c.kind == COLK_SCALAR
        && c.store == COLS_STR
        && c.col_type == COLT_TEXT
        && !c.is_map_key
        && !cols.get(c.parent as usize).is_none_or(|p| p.inexact)
        && !c.inexact
    {
        return DimInferAction::CollectArrFlags;
    }
    DimInferAction::Skip
}

/// Validates and computes a single-day preagg granule's scaled time bounds and
/// `(day_id, month_id)` (`sift_f2s_preagg_single_day` in `slot.c`).
#[inline]
pub fn check_single_day_time_zone(
    zflags: u32,
    nnull: u32,
    zmin: i64,
    zmax: i64,
    time_unit: i64,
) -> Option<(i64, i64, i32, i32)> {
    if (zflags & SIFT_ZONE_NONE) != 0 || nnull != 0 {
        return None;
    }
    let tmin = scale_time(zmin, time_unit);
    let tmax = scale_time(zmax, time_unit);
    if !day_time_ok(tmin) || !day_time_ok(tmax) {
        return None;
    }
    let day_id = scope_day_of(tmin);
    if day_id != scope_day_of(tmax) {
        return None;
    }
    Some((tmin, tmax, day_id, scope_month_of(tmin)))
}

/// Plans batched granule-header byte ranges within `room` bytes (`read_headers` in `slot.c`).
/// Returns `(count, Vec<(off, len, dst_off)>)`, or `None` if a granule fails `fits`.
pub fn plan_header_batch(
    sec_off: u64,
    hdrlen: u32,
    max_grans: usize,
    room: usize,
    gran_offs_lens: &[(u64, u32, bool)],
) -> Result<Vec<(u64, u32, u32)>, usize> {
    let mut rem = room;
    let mut out = Vec::with_capacity(gran_offs_lens.len().min(max_grans));
    for (n, &(data_off, data_len, fits)) in gran_offs_lens.iter().take(max_grans).enumerate() {
        if !fits {
            return Err(n);
        }
        let dlen = data_len as usize;
        if n > 0 && dlen > rem {
            break;
        }
        out.push((sec_off + data_off, hdrlen, (n as u32) * hdrlen));
        if dlen >= rem {
            break;
        }
        rem -= dlen;
    }
    Ok(out)
}

/// Per-row columns of one decoded granule: the scanned values and what hides a row.
#[derive(Debug)]
pub struct EntColumns<'a> {
    pub vals: &'a [i64],
    pub val_null: &'a [u8],
    pub excluded: Option<&'a [u8]>,
    pub dead: &'a [u16],
    pub members: &'a [i64],
    pub member_null: &'a [u8],
}

impl EntColumns<'_> {
    /// Row `i` is included, non-null, alive and, on an impure granule, owned.
    fn visible<E>(
        &self,
        i: usize,
        impure: bool,
        owns: &mut impl FnMut(i64) -> Result<bool, E>,
    ) -> Result<bool, E> {
        if self.excluded.is_some_and(|ex| ex[i] != 0)
            || self.val_null[i] != 0
            || u16_in_sorted(self.dead, i as u32)
        {
            return Ok(false);
        }
        Ok(!impure || (self.member_null[i] == 0 && owns(self.members[i])?))
    }
}

/// Scans one time stride `[stride * 256, min(n, (stride + 1) * 256))` of a decoded
/// granule, emitting visible `(time, gidx, row_ord)` entries (`ent_scan_stride` in `ent.c`).
pub fn scan_stride_entries<E>(
    gidx: u32,
    stride: u32,
    impure: bool,
    cols: &EntColumns<'_>,
    mut owns: impl FnMut(i64) -> Result<bool, E>,
) -> Result<Vec<(i64, u32, u32)>, E> {
    let start = (stride as usize).saturating_mul(SIFT_TSTRIDE_ROWS);
    let end = cols.vals.len().min(start.saturating_add(SIFT_TSTRIDE_ROWS));
    let mut out = Vec::new();
    for i in start..end {
        if cols.visible(i, impure, &mut owns)? {
            out.push((cols.vals[i], gidx, i as u32));
        }
    }
    Ok(out)
}

/// Scans an extra-ring column of a decoded granule in `[lo, hi]` (`ent_scan_ring` in `ent.c`).
pub fn scan_ring_entries<E>(
    gidx: u32,
    impure: bool,
    lo: i64,
    hi: i64,
    cols: &EntColumns<'_>,
    mut owns: impl FnMut(i64) -> Result<bool, E>,
) -> Result<Vec<(i64, u32, u32)>, E> {
    let mut out = Vec::new();
    for (i, &v) in cols.vals.iter().enumerate() {
        if (lo..=hi).contains(&v) && cols.visible(i, impure, &mut owns)? {
            out.push((v, gidx, i as u32));
        }
    }
    Ok(out)
}

/// Collects row indices matching `month` (or all non-excluded rows when
/// `month == SIFT_SCOPE_NO_MONTH`) (`ent_granule_cube` in `ent.c`).
pub fn select_granule_cube_rows(
    n: usize,
    month: i32,
    excluded: Option<&[u8]>,
    times: &[i64],
    time_null: &[u8],
) -> Vec<u32> {
    let mut out = Vec::with_capacity(n);
    for i in 0..n {
        if excluded.is_some_and(|ex| ex[i] != 0) {
            continue;
        }
        if month == SIFT_SCOPE_NO_MONTH || (time_null[i] == 0 && scope_month_of(times[i]) == month)
        {
            out.push(i as u32);
        }
    }
    out
}

#[derive(Debug)]
pub struct MarkProjectWantBaseArgs<'a0, 'a1, 'a2> {
    pub want: &'a0 mut [bool],
    pub member_leaf: i32,
    pub time_leaf: i32,
    pub excl_phys: i32,
    pub need_member: bool,
    pub need_time: bool,
    pub need_meas: bool,
    pub meas_mask: SiftMeasMask,
    pub base_meas_leaves: &'a1 [i32],
    pub ring_leaves: &'a2 [i32],
    pub want_extra: u8,
}
/// Computes `want[leaf] = true` for member, time, exclusion, base measures, and extra rings
/// (`sift_f2s_project_want` in `ent.c`).
pub fn mark_project_want_base(
    MarkProjectWantBaseArgs {
        want,
        member_leaf,
        time_leaf,
        excl_phys,
        need_member,
        need_time,
        need_meas,
        meas_mask,
        base_meas_leaves,
        ring_leaves,
        want_extra,
    }: MarkProjectWantBaseArgs<'_, '_, '_>,
) {
    if need_member
        && let Ok(i) = usize::try_from(member_leaf)
        && i < want.len()
    {
        want[i] = true;
    }
    if need_time
        && let Ok(i) = usize::try_from(time_leaf)
        && i < want.len()
    {
        want[i] = true;
    }
    if let Ok(i) = usize::try_from(excl_phys)
        && i < want.len()
    {
        want[i] = true;
    }
    if need_meas {
        for (m, &phys) in base_meas_leaves.iter().enumerate() {
            if meas_mask.test(m as u32)
                && let Ok(i) = usize::try_from(phys)
                && i < want.len()
            {
                want[i] = true;
            }
        }
    }
    for (q, &rl) in ring_leaves.iter().enumerate() {
        if ((want_extra >> q) & 1) != 0
            && let Ok(i) = usize::try_from(rl)
            && i < want.len()
        {
            want[i] = true;
        }
    }
}

pub const SIFT_F2S_NEED_MEMBER: u32 = 1;
pub const SIFT_F2S_NEED_MEAS: u32 = 8;

/// Inputs to [`plan_decode_sel`] (`decode_sel` in `src/col/f2/scope/ent.c`).
#[derive(Copy, Clone, Debug, Default)]
pub struct DecodeSelInput {
    pub need: u32,
    pub dflags: u32,
    pub has_at: bool,
    pub r_want_filter: bool,
    pub excl_leaf: i32,
    pub em_needed: bool,
    pub has_mem_gidx: bool,
    pub g: u32,
    pub phys_first: u32,
    pub base: u32,
    pub mem_gidx: u32,
    pub has_pm: bool,
    pub has_mem_codec: bool,
    pub ndsets: u8,
    pub dset_filter_meas: i16,
    pub meas_mask: SiftMeasMask,
    pub map_mask: SiftMeasMask,
}

/// Planned decode flags for `decode_sel` (`src/col/f2/scope/ent.c`).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct DecodeSelPlan {
    pub want_filter: bool,
    pub batch: bool,
    pub reuse: bool,
    pub member_first: bool,
    pub dset_p1: u8,
    pub project_need: u32,
}

/// Computes `decode_sel` mode flags (`DEC_BATCH=1`, `DEC_MEMBER_FIRST=2`, `DEC_REUSE_MEMBER=4`).
pub fn plan_decode_sel(inp: &DecodeSelInput) -> DecodeSelPlan {
    let want_filter = inp.r_want_filter && inp.excl_leaf >= 0;
    let batch = (inp.dflags & 1) != 0;
    let need_member = (inp.need & SIFT_F2S_NEED_MEMBER) != 0;
    let reuse = (inp.dflags & 4) != 0
        && !inp.has_at
        && need_member
        && inp.has_mem_gidx
        && inp.g >= inp.phys_first
        && inp.mem_gidx == inp.base.wrapping_add(inp.g - inp.phys_first);
    let member_first = batch
        && (inp.dflags & 2) != 0
        && !inp.has_at
        && need_member
        && inp.has_pm
        && !inp.em_needed
        && (!inp.has_mem_codec || reuse);
    let dset_p1 = if (inp.need & SIFT_F2S_NEED_MEAS) != 0
        && inp.ndsets >= 2
        && inp.dset_filter_meas >= 0
        && inp
            .meas_mask
            .or(inp.map_mask)
            .test(inp.dset_filter_meas as u32)
    {
        (inp.dset_filter_meas as u8) + 1
    } else {
        0
    };
    let project_need = if reuse {
        inp.need & !SIFT_F2S_NEED_MEMBER
    } else {
        inp.need
    };
    DecodeSelPlan {
        want_filter,
        batch,
        reuse,
        member_first,
        dset_p1,
        project_need,
    }
}

/// Converts exclusion-column null flags (`enl[i] != 0` means live) into excluded flags
/// (`out[i] = 1` means excluded) (`decode_sel` in `ent.c`).
#[inline]
pub fn invert_nulls_to_excluded(enl: &[u8], out: &mut [u8]) {
    for (d, &nl) in out.iter_mut().zip(enl.iter()) {
        *d = u8::from(nl == 0);
    }
}

/// Adaptive 2-way intersection counting how many queried `keys` (sorted ascending)
/// `member` owns in an in-memory CSR pair map (`ent_owns_count` in `ent.c`).
/// Stops at 1 when `semi` is true.
pub fn ent_owns_count_mem(
    member_ids: &[i64],
    offsets: &[u64],
    key_ordinals: &[u32],
    scope_keys: &[i64],
    member: i64,
    keys: &[i64],
    semi: bool,
) -> u32 {
    if keys.is_empty() || member_ids.is_empty() {
        return 0;
    }
    let Ok(mi) = member_ids.binary_search(&member) else {
        return 0;
    };
    let start = offsets[mi] as usize;
    let end = offsets[mi + 1] as usize;
    let owned = &key_ordinals[start..end];
    let mut owners = 0u32;
    if owned.len() <= keys.len() {
        for &ord in owned {
            let k = scope_keys[ord as usize];
            if keys.binary_search(&k).is_ok() {
                owners += 1;
                if semi {
                    return 1;
                }
            }
        }
    } else {
        for &k in keys {
            if let Ok(kord) = scope_keys.binary_search(&k)
                && owned.binary_search(&(kord as u32)).is_ok()
            {
                owners += 1;
                if semi {
                    return 1;
                }
            }
        }
    }
    owners
}
