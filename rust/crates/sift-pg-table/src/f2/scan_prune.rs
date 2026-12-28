use core::ffi::c_void;
use sift_abi::HostRel;
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CScanRoot {
    pub block: u32,
    pub level: u16,
    pub version: u64,
}
use crate::leaf::scan_prune::pr_rows_try as sift_r3_pr_rows_try;
use crate::leaf::scan_prune::{
    pr_granule_try, pr_init_hook, pr_part, pr_slab, sp_freeze_parts, sp_reinit,
};
pub unsafe fn sift_rs_tbl_f2_prune_part(
    p: *const c_void,
    has_col_delta: bool,
    d: *const c_void,
) -> bool {
    if p.is_null() {
        return false;
    }
    unsafe { pr_part(p.cast(), has_col_delta, d.cast()) }
}
pub unsafe fn sift_rs_tbl_f2_prune_slab(p: *const c_void, tv: *const c_void) -> bool {
    if p.is_null() {
        return false;
    }
    unsafe { pr_slab(p.cast(), tv) }
}
pub unsafe fn sift_rs_tbl_f2_prune_granule(
    p: *const c_void,
    rel: *mut HostRel,
    store: *const sift_abi::handles::SiftF2Store,
    pin: *mut c_void,
    g: u32,
    gm: *const c_void,
    out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe { pr_granule_try(p, rel, store.cast(), pin.cast(), g, gm.cast(), out) }?;
    Ok(())
}
pub unsafe fn sift_rs_tbl_f2_prune_rows(
    p: *const c_void,
    gb: *mut c_void,
    sel: *mut u64,
    out: &mut u16,
) -> Result<(), sift_host::SiftError> {
    unsafe { sift_r3_pr_rows_try(p.cast(), gb.cast(), sel, out) }?;
    Ok(())
}
pub fn sift_rs_tbl_f2_prune_init() {
    unsafe { pr_init_hook() };
}
pub unsafe fn sift_rs_scan_freeze_parts(par: *mut c_void, view: *const c_void, end: usize) {
    unsafe { sp_freeze_parts(par.cast(), view.cast(), end) };
}
pub unsafe fn sift_rs_tbl_f2_parallelscan_reinitialize(pscan: *mut c_void) {
    unsafe { sp_reinit(pscan.cast()) };
}
