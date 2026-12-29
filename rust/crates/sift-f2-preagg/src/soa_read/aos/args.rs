use super::*;

/// Result metadata returned by [`soa_gran_unpack_projected_into`].
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct SoaAosUnpackResult {
    pub ncells: usize,
    pub pruned_all: bool,
    pub budget_exceeded: bool,
    pub stats: SoaDecodeStats,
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
