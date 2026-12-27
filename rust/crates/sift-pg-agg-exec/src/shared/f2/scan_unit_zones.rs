//! C-ABI data shared by aggregate execution and `sift-ffi` (f2 scan unit zones).

/// C-ABI mirror of `SiftUnitZone` (`src/core/scan_types.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftUnitZone {
    pub min: i64,
    pub max: i64,
    pub rows: u32,
    pub nnull: u32,
    pub loose: u32,
    pub lmin: i64,
    pub lmax: i64,
    pub exact: bool,
    pub vals: bool,
}
