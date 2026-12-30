//! Pure-Rust C-ABI wire types and constants extracted from `sift-pg-agg-exec` (`#![forbid(unsafe_code)]`).

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CTwoArmMeta {
    pub arm_idx: u32,
    pub source_rel_id: u64,
    pub eligible_preagg: bool,
    pub stored_preagg: bool,
    pub disjoint: bool,
    pub has_id_col: bool,
    pub has_inner_distinct: bool,
    pub key_mask: u64,
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct CTwoCohortAssign {
    pub cohort_id: u32,
    pub mode: u8,
    pub paired_partner: i32,
}
