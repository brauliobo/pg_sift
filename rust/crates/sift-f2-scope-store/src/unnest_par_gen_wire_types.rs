//! Pure-Rust C-ABI wire types and constants extracted from `sift-pg-f2-scope` (`#![forbid(unsafe_code)]`).

pub const GROUP_SIGN_BIT: u64 = 1u64 << 63;

pub const UPS_ATTR: u8 = 1;

pub const UPS_ELEM: u8 = 2;

pub const UPS_DERIVE: u8 = 3;

pub const UPS_DIM: u8 = 4;

pub const UPS_DIM_KEXPR: u8 = 5;

#[derive(Copy, Clone, Debug, Default)]
pub struct CUnParSrc {
    pub kind: u8,
    pub slot: i32,
    pub pay: i32,
    pub typid: u32,
    pub is_str: bool,
}

#[derive(Copy, Clone, Debug, Default)]
pub struct CUnParAgg {
    pub kind: u32,
    pub src: CUnParSrc,
    pub n_slot: i8,
    pub v_slot: i8,
    pub is_float: bool,
    pub is_wide: bool,
}
