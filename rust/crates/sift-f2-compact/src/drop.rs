//! Retention partition-part dropping (`drop/{parts,plan}.{h,c}`) and safe full
//! partition drop with atomic manifest publish and FSM extent retirement.

/// Converts a microsecond timestamp cutoff into the unit of a time column, rounding up
/// so no row strictly newer than `clock_us` is considered expired (`sift_drop_cutoff_units`).
#[inline]
pub const fn drop_cutoff_units(clock_us: i64, unit: i64) -> i64 {
    clock_us / unit + if clock_us % unit > 0 { 1 } else { 0 }
}
