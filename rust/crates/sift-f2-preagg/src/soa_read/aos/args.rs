use super::*;
use crate::soa::span_match::CachedDimMatcher;
use crate::wire::SIFT_PREAGG_MAX_DIMS;

/// Result metadata returned by [`soa_gran_unpack_projected_into`].
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct SoaAosUnpackResult {
    pub ncells: usize,
    pub pruned_all: bool,
    pub budget_exceeded: bool,
    pub stats: SoaDecodeStats,
}

/// Reusable per-granule scratch buffers shared across all decoded blocks.
#[derive(Default)]
pub(crate) struct DecodeScratch {
    pub(crate) rows: Vec<u64>,
    pub(crate) flags: Vec<u64>,
    pub(crate) tmp: Vec<u64>,
    pub(crate) tmp2: Vec<u64>,
    pub(crate) tmp3: Vec<u64>,
    pub(crate) tmp4: Vec<u64>,
    pub(crate) fcnt: Vec<u64>,
    pub(crate) bm: Vec<u8>,
    pub(crate) bm2: Vec<u8>,
    pub(crate) meas: Vec<PreaggMeasure>,
    pub(crate) float_sc: FloatDecodeScratch,
    pub(crate) sel: Vec<u32>,
    pub(crate) bound_dims: [Vec<u64>; SIFT_PREAGG_MAX_DIMS],
    pub(crate) dim_matchers: [CachedDimMatcher; SIFT_PREAGG_MAX_DIMS],
    pub(crate) bound_order: [u8; SIFT_PREAGG_MAX_DIMS],
    pub(crate) bound_order_len: usize,
}

impl DecodeScratch {
    pub(crate) fn with_capacity(max_n: usize) -> Self {
        Self {
            rows: Vec::with_capacity(max_n),
            flags: Vec::with_capacity(max_n),
            tmp: Vec::with_capacity(max_n),
            tmp2: Vec::with_capacity(max_n),
            tmp3: Vec::new(),
            tmp4: Vec::new(),
            fcnt: Vec::new(),
            bm: Vec::with_capacity(max_n),
            bm2: Vec::new(),
            meas: Vec::with_capacity(max_n),
            float_sc: FloatDecodeScratch::default(),
            sel: Vec::with_capacity(max_n),
            bound_dims: core::array::from_fn(|_| Vec::new()),
            dim_matchers: core::array::from_fn(|_| CachedDimMatcher::default()),
            bound_order: [0u8; SIFT_PREAGG_MAX_DIMS],
            bound_order_len: 0,
        }
    }
}

/// Precomputed byte offsets within a single canonical AoS cell (`WireLayout::Compact`).
#[derive(Copy, Clone, Debug)]
pub(crate) struct AosCellLayout {
    pub cell_size: usize,
    pub meas_off: usize,
    pub bins_off: usize,
    pub fact_off: usize,
    pub fact_meas_off: usize,
    pub fact_bins_off: usize,
    pub fact_enum_off: usize,
    pub fact_enum_nn_off: usize,
    pub sketches_off: usize,
    pub dists_off: usize,
    pub has_bins: bool,
    pub per_fact: bool,
    pub has_enum: bool,
    pub has_enum_nn: bool,
    pub nmeas: usize,
    pub nsketches: usize,
    pub ndist: usize,
    pub default_meas_flags: [u32; SIFT_PREAGG_MAX_MEAS],
}
