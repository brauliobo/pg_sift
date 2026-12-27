//! `SEC_PREAGG_FAMILY_META` (`"PAFM"` ver 1/2) and `SEC_PREAGG_CELL_COUNTS` (`"PACC"` v1).

/// 8-byte per-(cube, granule) exact cell count entry (`SiftPreaggGranCount`).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct PreaggGranCount {
    pub ncells: u32,
    pub min_block_cells: u16,
    pub prunable_dim_mask: u16,
}

impl PreaggGranCount {
    pub const WIRE_SIZE: usize = 8;
}
