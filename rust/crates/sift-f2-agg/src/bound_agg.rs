//! What the stored cells of a cube give to each aggregate of a query.

use sift_abi::agg::{SAGG_C_I32, SAGG_C_TEXT, SVEC_I32, SVEC_I64, SVEC_STRVIEW};

/// Where the distinct values of an aggregate come from.
#[repr(C, i32)]
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub enum DistSource {
    #[default]
    None,
    /// The key of a dimension of the cube.
    Dim(i32),
    /// The one value that this column of the part has in the granule.
    ZoneConst(i32),
    /// A stored set of values.
    List(i32),
}
impl DistSource {
    pub const fn dim(self) -> Option<i32> {
        match self {
            Self::Dim(d) => Some(d),
            _ => None,
        }
    }
    pub const fn is_scalar(self) -> bool {
        matches!(self, Self::Dim(_) | Self::ZoneConst(_))
    }
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub struct BoundAgg {
    /// The measure of the cube, or one of the `MAP_*` markers.
    pub meas: i32,
    pub dist: DistSource,
    /// The measure that tells the cells with only NULL inputs, or -1.
    pub nn_meas: i32,
    /// The vector type of the distinct values.
    pub vtype: u32,
    /// The bins of the cube that count for the aggregate.
    pub bin_mask: u8,
    pub enum_hash: u64,
}
impl BoundAgg {
    pub const fn is_text(&self) -> bool {
        self.vtype == SVEC_STRVIEW
    }
    pub fn reads_bin(&self, bin: usize) -> bool {
        (self.bin_mask >> bin) & 1 != 0
    }
    pub fn same_values(&self, other: &Self) -> bool {
        (self.dist, self.vtype, self.nn_meas) == (other.dist, other.vtype, other.nn_meas)
    }
}

/// The vector type of the distinct values of an argument of this class.
pub const fn dist_vtype(class: u32) -> u32 {
    match class {
        SAGG_C_TEXT => SVEC_STRVIEW,
        SAGG_C_I32 => SVEC_I32,
        _ => SVEC_I64,
    }
}

/// Marks the aggregates from `start` on that `same` accepts as seen and lists them in `group`.
pub fn group_aggs(start: usize, seen: &mut [bool], group: &mut [i32], same: impl Fn(usize) -> bool) -> usize {
    let mut n = 0;
    for (j, seen) in seen.iter_mut().enumerate().skip(start).filter(|(j, _)| same(*j)) {
        *seen = true;
        group[n] = j as i32;
        n += 1;
    }
    n
}

/// The cost of reading distinct values from elsewhere than a dimension.
pub fn dist_score(aggs: &[BoundAgg]) -> i32 {
    let score = |agg: &BoundAgg| match agg.dist {
        DistSource::List(_) => 10,
        DistSource::ZoneConst(_) => 20,
        DistSource::None | DistSource::Dim(_) => 0,
    };
    aggs.iter().map(score).sum()
}
