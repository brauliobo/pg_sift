//! Which stored sketches may answer a quantile of the whole index.

use sift_f2_wire::caps::{SIFT_DERIVED_GLOBAL_MEMBER, SIFT_DERIVED_HAS_WHERE_EXC};

use crate::wire::SIFT_PCUBE_ELEMENTS;

pub const PSK_KLL: u16 = 4;

/// The position of the quantile sketch of `leaf` in the cube of all rows.
#[must_use]
pub fn sketch_column(
    cube_flags: u8,
    sketches: impl Iterator<Item = (u16, u16)>,
    leaf: i32,
) -> Option<usize> {
    if cube_flags & SIFT_PCUBE_ELEMENTS != 0 {
        return None;
    }
    let mut sketches = sketches;
    sketches.position(|(at, kind)| i32::from(at) == leaf && kind >= PSK_KLL)
}

/// Whether a record summarizes exactly the rows that are live in its source.
#[must_use]
pub const fn record_exact(derived_gen: u64, src_dv_gen: u64, src_ndead: u32, flags: u32) -> bool {
    derived_gen != 0 && src_dv_gen == 0 && src_ndead == 0 && flags & SIFT_DERIVED_HAS_WHERE_EXC == 0
}

#[must_use]
pub const fn is_global_member(flags: u32) -> bool {
    flags & SIFT_DERIVED_GLOBAL_MEMBER != 0
}

/// Whether the global rollup covers exactly the visible parts.
#[must_use]
pub const fn global_covers(members: i32, parts: i32, global_rows: u64, linked_rows: u64) -> bool {
    members == parts && global_rows == linked_rows
}
