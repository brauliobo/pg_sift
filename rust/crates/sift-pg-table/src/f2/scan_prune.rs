#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CScanRoot {
    pub block: u32,
    pub level: u16,
    pub version: u64,
}
pub fn sift_rs_tbl_f2_prune_init() {
    unsafe { crate::leaf::scan_prune::pr_init_hook() };
}
