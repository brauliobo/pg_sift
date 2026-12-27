//! Descriptor work of `sift.drop_parts_before`.

use std::collections::HashMap;

use sift_abi::format::SIFT_PART_FLAG_UNFROZEN;

/// The facts of a part descriptor the retention reads.
#[derive(Copy, Clone, Debug, Default)]
pub struct PartAge {
    pub part_gen: u64,
    pub flags: u16,
    pub tid_min: u64,
    pub tid_max: u64,
    pub dv_max_xid: u64,
    pub max_xid: u64,
}

/// Position of each listed generation in `parts`.
#[must_use]
pub fn positions(parts: impl Iterator<Item = u64>, gens: &[u64]) -> Vec<usize> {
    let by_gen: HashMap<u64, usize> = parts.enumerate().map(|(i, g)| (g, i)).collect();
    gens.iter().map(|g| by_gen[g]).collect()
}

/// The newest id that wrote or deleted a row of the parts; 0 when every one is frozen
/// and has no deleter.
#[must_use]
pub fn newest_xid(parts: impl Iterator<Item = PartAge>) -> u64 {
    parts
        .map(|p| {
            let wrote = if u32::from(p.flags) & SIFT_PART_FLAG_UNFROZEN != 0 {
                p.max_xid
            } else {
                0
            };
            p.dv_max_xid.max(wrote)
        })
        .max()
        .unwrap_or(0)
}

/// The vblock span of a part that holds table rows.
#[must_use]
pub const fn vblock_span(p: PartAge) -> Option<(u32, u32)> {
    if p.tid_max == 0 {
        return None;
    }
    Some(((p.tid_min >> 16) as u32, (p.tid_max >> 16) as u32))
}
