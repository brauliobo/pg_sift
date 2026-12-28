//! Safe GPU query eligibility, domain/type classification, slot allocation,
//! date_bin shift math, top-K descriptor encoding, and covered-granule
//! partitioning/binary-search moved out of `src/agg/gpu.c`.
//!
//! 100% `#![forbid(unsafe_code)]`.

pub const GPU_MODE_OFF: i32 = 0;
pub const GPU_MODE_ON: i32 = 2;

pub(crate) const GPU_MAX_COLS: usize = 32;

pub use crate::approx::{OID_DATE, OID_INT2, OID_INT4, OID_INT8, OID_TEXT};
pub(crate) use crate::approx::{OID_TIMESTAMP, OID_TIMESTAMPTZ, OID_VARCHAR};
pub(crate) use crate::ast::OID_FLOAT4;
pub use crate::ast::OID_FLOAT8;
pub use sift_abi::agg::{
    SCMP_EQ, SCMP_GE, SCMP_GT, SCMP_LE, SCMP_LT, SCMP_NE, SVEC_F64, SVEC_I32, SVEC_I64,
};

pub(crate) const BT_LESS: i32 = 1;
pub(crate) const BT_LESS_EQUAL: i32 = 2;
pub(crate) const BT_EQUAL: i32 = 3;
pub(crate) const BT_GREATER_EQUAL: i32 = 4;
pub(crate) const BT_GREATER: i32 = 5;

pub use sift_abi::agg::{SAGG_C_TEXT, SAGG_COUNT, SAGG_COUNT_STAR};
pub(crate) const SIFT_CMP_GT: i32 = 5;

pub(crate) const BIN_SHIFT_MIN: i64 = 320_000_000_000_000_000;
pub(crate) const BIN_STRIDE_MAX: i64 = 1_000_000_000_000_000_000;

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum GpuDomain {
    None,
    Int,
    Date,
    Ts,
    Tstz,
    F64,
}

#[inline]
pub fn domain_of(typid: u32) -> GpuDomain {
    match typid {
        OID_INT2 | OID_INT4 | OID_INT8 => GpuDomain::Int,
        OID_DATE => GpuDomain::Date,
        OID_TIMESTAMP => GpuDomain::Ts,
        OID_TIMESTAMPTZ => GpuDomain::Tstz,
        OID_FLOAT4 | OID_FLOAT8 => GpuDomain::F64,
        _ => GpuDomain::None,
    }
}

#[inline]
pub fn zone_domain(dom: GpuDomain) -> bool {
    matches!(
        dom,
        GpuDomain::Int | GpuDomain::Date | GpuDomain::Ts | GpuDomain::Tstz
    )
}

#[inline]
pub fn vec_type_of(typid: u32) -> u32 {
    match typid {
        OID_INT2 | OID_INT4 | OID_DATE => SVEC_I32,
        OID_FLOAT4 | OID_FLOAT8 => SVEC_F64,
        _ => SVEC_I64,
    }
}

#[inline]
pub fn is_text_oid(typid: u32) -> bool {
    typid == OID_TEXT || typid == OID_VARCHAR
}

/// Maps PG btree strategy (and negator strategy) to `SCMP_*`, or `-1` if unsupported.
#[inline]
pub fn cmp_op_from_strategy(strat: i32, neg_strat: i32) -> i32 {
    match strat {
        BT_LESS => SCMP_LT,
        BT_LESS_EQUAL => SCMP_LE,
        BT_EQUAL => SCMP_EQ,
        BT_GREATER_EQUAL => SCMP_GE,
        BT_GREATER => SCMP_GT,
        _ => {
            if neg_strat == BT_EQUAL {
                SCMP_NE
            } else {
                -1
            }
        }
    }
}

/// Returns the comparison vector type for `var_typid op const_typid`, or `None` if incompatible.
#[inline]
pub fn compare_vec_type(var_typid: u32, const_typid: u32, cmp: i32) -> Option<u32> {
    let dom = domain_of(var_typid);
    if dom == GpuDomain::None || dom != domain_of(const_typid) || cmp < 0 {
        return None;
    }
    if dom == GpuDomain::F64 {
        Some(SVEC_F64)
    } else if vec_type_of(var_typid) == SVEC_I64 || vec_type_of(const_typid) == SVEC_I64 {
        Some(SVEC_I64)
    } else {
        Some(SVEC_I32)
    }
}

/// Returns whether a numeric/timestamp `IN` list is eligible on the device.
#[inline]
pub fn in_list_domain_ok(var_typid: u32, elem_typid: u32, nin: usize) -> bool {
    let dom = domain_of(var_typid);
    dom != GpuDomain::None
        && dom != GpuDomain::F64
        && dom == domain_of(elem_typid)
        && nin < GPU_MAX_COLS
}

#[derive(Debug)]
pub struct DeviceShapeOkArgs {
    pub gpu_mode: i32,
    pub nderive: i32,
    pub has_vqual: bool,
    pub nsets: i32,
    pub nfuncs: i32,
    pub naggs: i32,
    pub has_jsonqual: bool,
    pub all_keys_plain: bool,
    pub all_aggs_plain: bool,
}
/// Checks `device_shape(spec)`.
pub fn device_shape_ok(
    DeviceShapeOkArgs {
        gpu_mode,
        nderive,
        has_vqual,
        nsets,
        nfuncs,
        naggs,
        has_jsonqual,
        all_keys_plain,
        all_aggs_plain,
    }: DeviceShapeOkArgs,
) -> bool {
    gpu_mode != GPU_MODE_OFF
        && nderive == 0
        && !has_vqual
        && nsets == 0
        && nfuncs == 0
        && naggs > 0
        && !has_jsonqual
        && all_keys_plain
        && all_aggs_plain
}

/// Checks `topn_shape(spec)`.
#[inline]
pub fn topn_shape_ok(nkeys: i32, with_ties: bool, key0_typid: u32) -> bool {
    let dom = domain_of(key0_typid);
    nkeys == 1 && !with_ties && dom != GpuDomain::None && dom != GpuDomain::F64
}

/// Checks `sift_agg_gpu_topn_forced(spec)`.
#[inline]
pub fn topn_forced(gpu_mode: i32, nkeys: i32, with_ties: bool, key0_typid: u32) -> bool {
    gpu_mode == GPU_MODE_ON && topn_shape_ok(nkeys, with_ties, key0_typid)
}

/// Computes `base = origin - ((BIN_SHIFT_MIN / stride_us + 1) * stride_us)` for `compile_bin`.
#[inline]
pub fn bin_shift_base(date_source: bool, stride_us: i64, origin: i64) -> Option<i64> {
    if date_source || stride_us <= 0 || stride_us > BIN_STRIDE_MAX {
        return None;
    }
    let shift = (BIN_SHIFT_MIN / stride_us + 1).checked_mul(stride_us)?;
    Some(origin.wrapping_sub(shift))
}

/// Allocates or finds the device column slot for `leaf` in `leaves[..*ncols]`.
#[inline]
pub fn slot_of_leaf(leaves: &mut [i32], ncols: &mut usize, leaf: i32) -> Option<usize> {
    for (i, &l) in leaves.iter().take(*ncols).enumerate() {
        if l == leaf {
            return Some(i);
        }
    }
    if leaf < 0 || *ncols >= leaves.len() {
        return None;
    }
    let idx = *ncols;
    leaves[idx] = leaf;
    *ncols += 1;
    Some(idx)
}

/// One sort item description for `device_topk`.
#[derive(Copy, Clone, Debug)]
pub struct TopkItemInput {
    pub pos: i32,
    pub agg_kind: u32,
    pub key_is_text: bool,
    pub collid_valid_c: bool,
    pub ordering_ok: bool,
    pub cmptype: i32,
    pub nulls_first: bool,
}

#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub struct DeviceTopk {
    pub k: u32,
    pub ncomp: u32,
    pub comp: [u32; 2],
    pub cover: bool,
}

/// Computes `SiftVkTopk` (`device_topk`).
pub fn build_device_topk(
    having: bool,
    topk: u32,
    ntopk: i32,
    nkeys: i32,
    naggs: i32,
    items: &[TopkItemInput],
) -> DeviceTopk {
    let mut out = DeviceTopk::default();
    if having || topk == 0 || ntopk <= 0 {
        return out;
    }
    let lim = (ntopk as usize).min(2).min(items.len());
    for it in &items[..lim] {
        let agg = it.pos - nkeys;
        let is_agg = agg >= 0;
        let bad = if is_agg {
            agg >= naggs || (it.agg_kind != SAGG_COUNT_STAR && it.agg_kind != SAGG_COUNT)
        } else {
            it.pos < 0
        };
        if bad {
            break;
        }
        if !is_agg && it.key_is_text && !it.collid_valid_c {
            break;
        }
        if !it.ordering_ok {
            break;
        }
        let idx = if is_agg { agg as u32 } else { it.pos as u32 };
        let desc_bit = u32::from(it.cmptype == SIFT_CMP_GT);
        let nf_bit = u32::from(it.nulls_first);
        let word = u32::from(is_agg) | (idx << 1) | (desc_bit << 9) | (nf_bit << 10);
        out.comp[out.ncomp as usize] = word;
        out.ncomp += 1;
    }
    out.k = if out.ncomp > 0 { topk } else { 0 };
    out.cover = (out.ncomp as i32) == ntopk;
    out
}

/// Sorts and deduplicates covered part generations ascending (`covered_gens`).
pub fn dedup_covered_gens(gens: &mut Vec<u64>) {
    gens.sort_unstable();
    gens.dedup();
}

/// One granule entry for partial-GPU / CPU-retry row filtering (`covered_rows`).
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct CpuGranule {
    pub gen_id: u64,
    pub granule: u32,
    pub mask_ptr: usize,
}

/// Partitions granules into fully covered `skip_gens` (no retry mask on any granule
/// of that generation) and sorted `partial_grans` for binary search in `cpu_rows`.
pub fn partition_covered_rows(mut grans: Vec<CpuGranule>) -> (Vec<u64>, Vec<CpuGranule>) {
    sift_host::sort::sort_unstable_by(&mut grans[..], &mut |a, b| {
        a.gen_id.cmp(&b.gen_id).then(a.granule.cmp(&b.granule))
    });
    let mut skip = Vec::new();
    let mut partial = Vec::new();
    let mut i = 0;
    while i < grans.len() {
        let g = grans[i].gen_id;
        let mut j = i;
        let mut has_retry = false;
        while j < grans.len() && grans[j].gen_id == g {
            has_retry |= grans[j].mask_ptr != 0;
            j += 1;
        }
        if has_retry {
            partial.extend_from_slice(&grans[i..j]);
        } else {
            skip.push(g);
        }
        i = j;
    }
    (skip, partial)
}

/// Looks up `(gen_id, granule)` in sorted `partial` granules:
/// - `None`: generation/granule not handled by GPU (scan all rows on CPU)
/// - `Some(0)`: granule fully handled by GPU (skip all rows on CPU; use empty mask)
/// - `Some(ptr)`: retry mask pointer for partial rows
#[inline]
pub fn lookup_cpu_granule(partial: &[CpuGranule], gen_id: u64, granule: u32) -> Option<usize> {
    let idx = partial
        .binary_search_by(|e| e.gen_id.cmp(&gen_id).then(e.granule.cmp(&granule)))
        .ok()?;
    Some(partial[idx].mask_ptr)
}
