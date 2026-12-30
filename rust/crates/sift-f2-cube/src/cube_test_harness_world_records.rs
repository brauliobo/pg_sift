//! Pure-Rust data records and constants extracted from `sift-pg-f2-scope-maint` (`#![forbid(unsafe_code)]`).

#[derive(Debug)]
pub struct SynthGran {
    pub member: Vec<i64>,
    pub time: Vec<i64>,
    pub dim0: Vec<i64>,
    pub meas0: Vec<i64>,
    pub m_min: i64,
    pub m_max: i64,
    pub t_min: i64,
    pub t_max: i64,
}

#[derive(Debug)]
pub struct WorldCase {
    pub name: &'static str,
    pub nmembers: u32,
    pub nkeys: u32,
    pub nparts: u32,
    pub g_per_part: u32,
    pub budgets: &'static [usize],
    pub flags: u32,
    pub outl: &'static str,
}
